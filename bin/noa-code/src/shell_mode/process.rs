use std::ffi::OsString;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, UNIX_EPOCH};

use noa_code_core::file_lock::{FileLock, LockError};
use noa_code_core::{ToolDisposition, ToolOutput};
use noa_code_tools::hooks::{BackgroundBashRunner, ShellOutput, with_shell_output};
use noa_code_tools::{BashProcess, BashProcessResult};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::Notify;

use super::{Capture, Display};
use crate::auto_permission::git_amend::{self, CommitHistory, GitSnapshot, SessionCommits};

use crate::background_sessions::{self, ChildTask, new_file as private_file};

const CHECK_OWNER: Duration = Duration::from_millis(50);

pub(crate) struct Runner {
    capture: Arc<Capture>,
    run: Option<PathBuf>,
    display: Option<Display>,
    state: Mutex<RunState>,
    changed: Notify,
    deadline_ms: AtomicU64,
}

#[derive(Default)]
enum RunState {
    #[default]
    Local,
    Running(Weak<Process>),
    Offered,
    Transferred,
}

struct Process {
    directory: PathBuf,
    _owner: FileLock,
    transferred: AtomicBool,
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.transferred.load(Ordering::Acquire)
            && let Ok(worker) = File::open(self.directory.join("worker.lock"))
            && let Ok(_worker) = FileLock::try_exclusive(worker)
        {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

pub(crate) struct Offer {
    runner: Arc<Runner>,
    process: Arc<Process>,
    respond: bool,
    ancestors: Vec<String>,
}

impl Offer {
    pub(crate) fn id(&self) -> &str {
        &self.runner.capture.id
    }

    pub(crate) fn record(&self) -> Value {
        json!({
            "id": self.id(),
            "process": self.process.directory.file_name().and_then(|name| name.to_str()).expect("Bash worker directory"),
            "output": self.runner.capture.path.as_os_str().as_bytes(),
            "respond": self.respond,
            "ancestors": self.ancestors,
            "deadline_ms": self.runner.deadline_ms.load(Ordering::Acquire),
        })
    }

    pub(crate) fn commit(self) {
        self.process.transferred.store(true, Ordering::Release);
        *self.runner.state.lock().expect("Bash worker state") = RunState::Transferred;
        self.runner.changed.notify_waiters();
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        let mut state = self.runner.state.lock().expect("Bash worker state");
        if matches!(*state, RunState::Offered) {
            *state = RunState::Running(Arc::downgrade(&self.process));
            self.runner.changed.notify_waiters();
        }
    }
}

#[noa_code_core::async_trait]
impl BackgroundBashRunner for Runner {
    fn supports_git_trace(&self) -> bool {
        git_amend::pending_observation().is_some()
    }

    async fn run(&self, process: BashProcess, output: Option<ShellOutput>) -> BashProcessResult {
        let observation = git_amend::pending_observation();
        let request = if let Some(observation) = &observation {
            serde_json::to_value(&process).and_then(|bash| {
                serde_json::to_vec(&json!({"bash":bash,"git_observation":observation.record()}))
            })
        } else {
            serde_json::to_vec(&process)
        };
        let Ok(request) = request else {
            return process.run().await;
        };
        let mut replay = match self
            .display
            .as_ref()
            .map(|display| Replay::open(&self.capture, display))
            .transpose()
        {
            Ok(replay) => replay,
            Err(_) => return process.run().await,
        };
        let (mut child, process_dir) = match self.spawn(&process) {
            Ok(started) => started,
            Err(_) if self.run.is_none() => return process.run().await,
            Err(error) => {
                return ToolOutput::error(format!("Cannot start background Bash: {error}")).into();
            }
        };
        drop(process);
        let result = self
            .wait(
                &mut child,
                &process_dir,
                request,
                output.as_ref(),
                replay.as_mut(),
            )
            .await;
        let mut capture = self.capture.file.lock().expect("background shell log");
        if let Ok(metadata) = capture.0.metadata() {
            capture.1 = metadata.len();
        }
        match result {
            Ok(result) => {
                if let Some(observation) = observation {
                    git_amend::record_evidence(&observation.commits, result.evidence);
                }
                result.bash
            }
            Err(error) => {
                ToolOutput::error(format!("Background Bash worker failed: {error}")).into()
            }
        }
    }
}

impl Runner {
    pub(super) fn new(capture: Arc<Capture>, run: Option<PathBuf>) -> Self {
        Self {
            capture,
            run,
            display: None,
            state: Mutex::default(),
            changed: Notify::new(),
            deadline_ms: AtomicU64::new(0),
        }
    }

    pub(super) fn displaying(capture: Arc<Capture>, display: Display) -> Self {
        Self {
            display: Some(display),
            ..Self::new(capture, None)
        }
    }

    pub(crate) fn can_offer(&self) -> bool {
        matches!(&*self.state.lock().expect("Bash worker state"), RunState::Running(process) if process.strong_count() > 0)
    }

    pub(crate) fn offered(&self) -> bool {
        matches!(
            *self.state.lock().expect("Bash worker state"),
            RunState::Offered
        )
    }

    pub(super) fn set_background_deadline(&self, limit: Duration) {
        let deadline = UNIX_EPOCH
            .elapsed()
            .unwrap_or_default()
            .saturating_add(limit);
        self.deadline_ms.store(
            u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX),
            Ordering::Release,
        );
    }

    pub(super) async fn settle_background(&self) {
        loop {
            let changed = self.changed.notified();
            {
                let mut state = self.state.lock().expect("Bash worker state");
                match *state {
                    RunState::Offered => (),
                    RunState::Running(_) => {
                        *state = RunState::Local;
                        return;
                    }
                    RunState::Local | RunState::Transferred => return,
                }
            }
            changed.await;
        }
    }

    pub(crate) fn offer(self: &Arc<Self>, respond: bool, ancestors: &[String]) -> Option<Offer> {
        let mut state = self.state.lock().expect("Bash worker state");
        let RunState::Running(process) = &*state else {
            return None;
        };
        let process = process.upgrade()?;
        *state = RunState::Offered;
        Some(Offer {
            runner: self.clone(),
            process,
            respond,
            ancestors: ancestors.to_vec(),
        })
    }

    fn spawn(&self, process: &BashProcess) -> io::Result<(tokio::process::Child, Arc<Process>)> {
        let directory = noa_code_tools::tempdir_in(root()?)?;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
        let owner = FileLock::exclusive(private_file(&directory.path().join("owner"))?)?;
        private_file(&directory.path().join("receiver"))?;
        private_file(&directory.path().join("worker.lock"))?;
        if let Some(run) = &self.run {
            register_worker(run, directory.path())?;
        }
        let diagnostics = private_file(&directory.path().join("diagnostics"))?;
        let output = self
            .capture
            .file
            .lock()
            .expect("background shell log")
            .0
            .try_clone()?;
        let mut command = crate::process_wrapper::tokio_command(&std::env::current_exe()?)?;
        process.configure_worker_environment(&mut command);
        let child = command
            .arg("bash-process-worker")
            .arg(directory.path())
            .process_group(0)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
            .env_remove("AWS_BEARER_TOKEN_BEDROCK")
            .env_remove("ANTHROPIC_AWS_API_KEY")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
            .env_remove("ANTHROPIC_FOUNDRY_API_KEY")
            .env_remove("ANTHROPIC_FOUNDRY_AUTH_TOKEN")
            .env_remove("OPENAI_API_KEY")
            .env_remove("TYPESAFE_API_KEY")
            .stdin(Stdio::piped())
            .stdout(output)
            .stderr(diagnostics)
            .spawn()?;
        Ok((
            child,
            Arc::new(Process {
                directory: directory.keep(),
                _owner: owner,
                transferred: AtomicBool::new(false),
            }),
        ))
    }

    async fn wait(
        &self,
        child: &mut tokio::process::Child,
        process: &Arc<Process>,
        request: Vec<u8>,
        output: Option<&ShellOutput>,
        mut replay: Option<&mut Replay<'_>>,
    ) -> io::Result<WorkerResult> {
        let mut input = child.stdin.take().expect("Bash worker stdin");
        input.write_all(&request).await?;
        drop(input);
        drop(request);
        let started = process.directory.join("started");
        while !started.is_file() {
            if let Some(status) = child.try_wait()?
                && !started.is_file()
            {
                return Err(worker_error(
                    &process.directory,
                    &format!("worker exited before starting ({status})"),
                ));
            }
            tokio::time::sleep(CHECK_OWNER).await;
        }
        *self.state.lock().expect("Bash worker state") = RunState::Running(Arc::downgrade(process));
        let mut wait = std::pin::pin!(child.wait());
        let mut answered_timeout = false;
        let status = loop {
            if let Some(replay) = replay.as_mut()
                && !output.is_some_and(ShellOutput::backgrounded)
            {
                replay.read(8)?;
            }
            tokio::select! {
                status = &mut wait => break status,
                _ = tokio::time::sleep(CHECK_OWNER) => {
                    if !answered_timeout && process.directory.join("timeout-request").is_file() {
                        let keep_running = match output {
                            Some(output) => output.continue_after_timeout().await,
                            None => false,
                        };
                        answer_timeout(&process.directory, keep_running)?;
                        answered_timeout = true;
                    }
                }
            }
        };
        if let Some(replay) = replay
            && !output.is_some_and(ShellOutput::backgrounded)
        {
            replay.read(usize::MAX)?;
        }
        loop {
            let changed = self.changed.notified();
            {
                let mut state = self.state.lock().expect("Bash worker state");
                if matches!(*state, RunState::Running(_)) {
                    *state = RunState::Local;
                    break;
                }
            }
            changed.await;
        }
        let status = status?;
        if !status.success() {
            return Err(worker_error(
                &process.directory,
                &format!("worker exited with {status}"),
            ));
        }
        read_result(&process.directory)
    }
}

fn worker_error(directory: &Path, reason: &str) -> io::Error {
    let path = directory.join("diagnostics");
    let text = (|| -> io::Result<String> {
        let mut text = String::new();
        File::open(path)?.take(4096).read_to_string(&mut text)?;
        Ok(text)
    })()
    .unwrap_or_default();
    match text.lines().find(|line| !line.trim().is_empty()) {
        Some(detail) => io::Error::other(format!("{reason}: {detail}")),
        None => io::Error::other(reason.to_owned()),
    }
}

struct Replay<'a> {
    input: File,
    display: &'a Display,
    remainder: Vec<u8>,
}

impl<'a> Replay<'a> {
    fn open(capture: &Capture, display: &'a Display) -> io::Result<Self> {
        let mut input = File::open(&capture.path)?;
        input.seek(SeekFrom::End(0))?;
        Ok(Self {
            input,
            display,
            remainder: Vec::new(),
        })
    }

    fn read(&mut self, chunks: usize) -> io::Result<()> {
        let mut chunk = [0_u8; 8192];
        for _ in 0..chunks {
            let count = self.input.read(&mut chunk)?;
            if count == 0 {
                return Ok(());
            }
            self.remainder.extend_from_slice(&chunk[..count]);
            let end = match std::str::from_utf8(&self.remainder) {
                Err(error) if error.error_len().is_none() => error.valid_up_to(),
                _ => self.remainder.len(),
            };
            self.display
                .write(&String::from_utf8_lossy(&self.remainder[..end]))?;
            self.remainder.drain(..end);
        }
        Ok(())
    }
}

struct WorkerResult {
    bash: BashProcessResult,
    evidence: Option<CommitHistory>,
}

fn read_result(directory: &Path) -> io::Result<WorkerResult> {
    let response: Value = serde_json::from_reader(File::open(directory.join("result"))?)?;
    let content = response["content"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing Bash output"))?;
    let mut output = if response["is_error"] == true {
        ToolOutput::error(content)
    } else {
        ToolOutput::ok(content)
    };
    if let Some(result) = response.get("response").filter(|value| !value.is_null()) {
        output = output.with_response(result.clone());
    }
    let directory = serde_json::from_value::<Option<Vec<u8>>>(response["directory"].clone())?
        .map(|bytes| PathBuf::from(OsString::from_vec(bytes)));
    let evidence = response
        .get("git_evidence")
        .filter(|value| !value.is_null())
        .map(CommitHistory::from_record)
        .transpose()?;
    Ok(WorkerResult {
        bash: BashProcessResult {
            output,
            directory,
            viewed_text: response["viewed_text"] == true,
        },
        evidence,
    })
}

pub(crate) struct Received {
    pub(crate) id: String,
    pub(crate) output: PathBuf,
    pub(crate) respond: bool,
    pub(crate) ancestors: Vec<String>,
    pub(crate) git_history: Option<SessionCommits>,
    deadline_ms: u64,
    directory: PathBuf,
    _receiver: FileLock,
}

impl Received {
    pub(crate) fn bind_run(&self, run: &Path) -> io::Result<()> {
        register_worker(run, &self.directory)
    }

    pub(crate) fn receive(record: &Value) -> io::Result<Self> {
        let id = crate::managed_sessions::parse_session_id(field(record, "id")?)
            .map_err(io::Error::other)?;
        let ancestors = crate::background_tasks::agent_handoff::decode_ancestry(record)?;
        let process = Path::new(field(record, "process")?);
        if process.file_name() != Some(process.as_os_str()) {
            return Err(io::Error::other("Invalid carried Bash process directory"));
        }
        let directory = crate::settings::private_directory(&root()?.join(process))?
            .ok_or_else(|| io::Error::other("Missing carried Bash process"))?;
        let bytes: Vec<u8> = serde_json::from_value(record["output"].clone())?;
        let output = PathBuf::from(OsString::from_vec(bytes));
        let output_name = format!("noa-code-bash-{id}.output");
        if !output.is_absolute()
            || output.file_name().and_then(|name| name.to_str()) != Some(&output_name)
        {
            return Err(io::Error::other("Invalid carried Bash output path"));
        }
        if !directory.join("started").is_file() {
            return Err(io::Error::other("Carried Bash process has not started"));
        }
        let receiver = FileLock::try_exclusive(File::open(directory.join("receiver"))?)?;
        Ok(Self {
            id,
            output,
            respond: record["respond"].as_bool().unwrap_or(true),
            ancestors,
            git_history: None,
            deadline_ms: record["deadline_ms"].as_u64().unwrap_or_default(),
            directory,
            _receiver: receiver,
        })
    }

    pub(crate) async fn wait(self) -> ToolOutput {
        match self.read_when_finished().await {
            Ok(Some(result)) => {
                if let Some(commits) = &self.git_history {
                    git_amend::record_evidence(commits, result.evidence);
                }
                let _ = fs::remove_dir_all(&self.directory);
                result.bash.output
            }
            Ok(None) => ToolOutput::error(
                "Carried background command was stopped after reaching its background time limit.",
            )
            .with_response(json!({"backgroundTimedOut":true})),
            Err(error) => ToolOutput::error(format!("Background Bash worker failed: {error}")),
        }
    }

    async fn read_when_finished(&self) -> io::Result<Option<WorkerResult>> {
        let mut worker = File::open(self.directory.join("worker.lock"))?;
        let clock = tokio::time::Instant::now();
        let wait = (self.deadline_ms != 0).then(|| {
            Duration::from_millis(self.deadline_ms)
                .saturating_sub(UNIX_EPOCH.elapsed().unwrap_or_default())
        });
        loop {
            worker = match FileLock::try_exclusive(worker) {
                Ok(_worker) => return read_result(&self.directory).map(Some),
                Err(LockError::Held(worker)) => worker,
                Err(LockError::Failed(error)) => return Err(error),
            };
            let delay = match wait.map(|remaining| remaining.saturating_sub(clock.elapsed())) {
                Some(remaining) if remaining.is_zero() => return Ok(None),
                Some(remaining) => remaining.min(CHECK_OWNER),
                None => CHECK_OWNER,
            };
            if self.directory.join("timeout-request").is_file() {
                answer_timeout(&self.directory, true)?;
            }
            tokio::time::sleep(delay).await;
        }
    }
}

impl Drop for Received {
    fn drop(&mut self) {
        if let Ok(worker) = File::open(self.directory.join("worker.lock"))
            && let Ok(_worker) = FileLock::try_exclusive(worker)
            && let Ok(owner) = File::open(self.directory.join("owner"))
            && let Ok(_owner) = FileLock::try_exclusive(owner)
        {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
}

fn field<'a>(record: &'a Value, name: &str) -> io::Result<&'a str> {
    record[name]
        .as_str()
        .ok_or_else(|| io::Error::other(format!("Missing carried Bash {name}")))
}

fn root() -> io::Result<PathBuf> {
    let root = crate::managed_sessions::state_directory()?.join("bash-processes");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    crate::settings::private_directory(&root)?
        .ok_or_else(|| io::Error::other("Missing private Bash worker directory"))
}

fn register_worker(run: &Path, worker: &Path) -> io::Result<()> {
    let name = worker.file_name().expect("Bash worker name");
    background_sessions::register_child_task(
        run,
        ChildTask::Bash,
        name,
        &worker.join("worker.lock"),
    )
}

fn answer_timeout(directory: &Path, keep_running: bool) -> io::Result<()> {
    let marker = if keep_running {
        "timeout-continue"
    } else {
        "timeout-stop"
    };
    match private_file(&directory.join(marker)) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

async fn request_timeout_decision(directory: PathBuf) -> bool {
    if private_file(&directory.join("timeout-request")).is_err() {
        return false;
    }
    loop {
        if directory.join("timeout-stop").is_file() {
            return false;
        }
        if directory.join("timeout-continue").is_file() {
            return true;
        }
        tokio::time::sleep(CHECK_OWNER).await;
    }
}

#[tokio::main(flavor = "current_thread")]
pub(crate) async fn run(directory: &Path) -> io::Result<()> {
    if directory.parent() != Some(root()?.as_path()) {
        return Err(io::Error::other("Invalid Bash worker directory"));
    }
    let directory = crate::settings::private_directory(directory)?
        .ok_or_else(|| io::Error::other("Missing Bash worker directory"))?;
    let owner = File::open(directory.join("owner"))?;
    let receiver = File::open(directory.join("receiver"))?;
    let _worker = FileLock::try_exclusive(File::open(directory.join("worker.lock"))?)?;
    let mut request = Vec::new();
    io::stdin().lock().read_to_end(&mut request)?;
    let mut request_value: Value = serde_json::from_slice(&request)?;
    drop(request);
    let observation = request_value
        .get("git_observation")
        .map(GitSnapshot::from_record)
        .transpose()?;
    let process: BashProcess = if observation.is_some() {
        serde_json::from_value(request_value["bash"].take())?
    } else {
        serde_json::from_value(request_value)?
    };
    let file = File::from(io::stdout().as_fd().try_clone_to_owned()?);
    let offset = file.metadata()?.len();
    let capture = Mutex::new((file, offset));
    let output = ShellOutput::new(
        move |chunk| Capture::write_chunk(&mut capture.lock().expect("Bash worker log"), chunk),
        Arc::default(),
    )
    .with_timeout_decision({
        let directory = directory.clone();
        move || request_timeout_decision(directory.clone())
    });
    let output = if process.separate_streams() {
        output
    } else {
        output.with_combined_streams()
    };
    private_file(&directory.join("started"))?;
    let work = async {
        let run = with_shell_output(output, process.with_worker_environment().run());
        match observation {
            Some(snapshot) => snapshot.observe(run).await,
            None => (run.await, None),
        }
    };
    let outcome = tokio::select! {
        biased;
        owners = owners_gone(owner, receiver) => Err(owners?),
        result = work => Ok(result),
    };
    let (result, evidence) = match outcome {
        Ok(finished) => finished,
        Err(_owners) => {
            return match fs::remove_dir_all(&directory) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            };
        }
    };
    let ToolDisposition::Completed(response) = result.output.disposition else {
        unreachable!("A launched Bash process has a completion result");
    };
    let pending = directory.join("result.pending");
    let mut result_file = private_file(&pending)?;
    serde_json::to_writer(
        &mut result_file,
        &json!({
            "content":result.output.content,"is_error":result.output.is_error,"response":response,
            "directory":result.directory.as_deref().map(|path|path.as_os_str().as_bytes()),
            "viewed_text":result.viewed_text,
            "git_evidence":evidence.as_ref().map(CommitHistory::record),
        }),
    )?;
    result_file.sync_data()?;
    fs::rename(pending, directory.join("result"))
}

async fn owners_gone(mut owner: File, mut receiver: File) -> io::Result<(FileLock, FileLock)> {
    loop {
        match FileLock::try_exclusive(owner) {
            Ok(locked_owner) => match FileLock::try_exclusive(receiver) {
                Ok(locked_receiver) => return Ok((locked_owner, locked_receiver)),
                Err(LockError::Held(file)) => {
                    receiver = file;
                    owner = locked_owner.into_unlocked()?;
                }
                Err(LockError::Failed(error)) => return Err(error),
            },
            Err(LockError::Held(file)) => owner = file,
            Err(LockError::Failed(error)) => return Err(error),
        }
        tokio::time::sleep(CHECK_OWNER).await;
    }
}

#[cfg(test)]
mod tests {
    use noa_code_agent::Interrupt;

    use super::*;
    use crate::background_tasks::{CHILD_SHELL, Tasks};

    #[tokio::test]
    async fn a_failed_handoff_keeps_the_owner_and_a_committed_handoff_releases_it() {
        let root = noa_code_tools::tempdir().unwrap();
        let directory = root.path().join("worker");
        fs::create_dir(&directory).unwrap();
        let owner = FileLock::exclusive(private_file(&directory.join("owner")).unwrap()).unwrap();
        let process = Arc::new(Process {
            directory: directory.clone(),
            _owner: owner,
            transferred: AtomicBool::new(false),
        });
        let capture = Arc::new(Capture::new().unwrap());
        let runner = Arc::new(Runner::new(capture.clone(), None));
        *runner.state.lock().unwrap() = RunState::Running(Arc::downgrade(&process));
        let tasks = Tasks::default();
        let agent = crate::managed_sessions::random_session_id().unwrap();
        let scope = tasks.child_shell_scope(&agent, None);
        let interrupt = Interrupt::default();
        let stop = interrupt.clone();
        runner.set_background_deadline(Duration::from_secs(1));
        CHILD_SHELL.sync_scope(scope.owner(), || {
            tasks.adopt_hosted_shell(
                capture.id.clone(),
                "fixture".into(),
                interrupt.clone(),
                true,
                (capture.path.clone(), runner.clone()),
                async move {
                    stop.until(std::future::pending::<()>()).await;
                    ToolOutput::error("Stopped fixture")
                },
            );
        });
        let offers = tasks.offer_handoff(&Default::default()).unwrap();
        assert_eq!(offers.shells[0].id(), capture.id);
        let record = offers.shells[0].record();
        assert_eq!(record["ancestors"], json!([agent]));
        assert_eq!(
            record["deadline_ms"],
            runner.deadline_ms.load(Ordering::Acquire)
        );
        drop(offers);
        assert!(tasks.has_running_tasks());
        assert!(!interrupt.requested());
        let offers = tasks.offer_handoff(&Default::default()).unwrap();
        let mut settling = std::pin::pin!(runner.settle_background());
        assert!(
            std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(settling.as_mut(), cx))
            })
            .await
            .is_pending()
        );
        tasks.release_handoff(offers);
        settling.await;
        assert!(!tasks.has_running_tasks());
        assert!(interrupt.requested());
        drop(process);
        assert!(directory.is_dir());
        FileLock::try_exclusive(File::open(directory.join("owner")).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn a_carried_bash_result_is_delivered_to_its_resumed_subagent_only() {
        let directory = noa_code_tools::tempdir().unwrap();
        let receiver = private_file(&directory.path().join("receiver")).unwrap();
        let receiver = FileLock::exclusive(receiver).unwrap();
        private_file(&directory.path().join("worker.lock")).unwrap();
        serde_json::to_writer(
            private_file(&directory.path().join("result")).unwrap(),
            &json!({"content":"original Bash output","is_error":false}),
        )
        .unwrap();
        let tasks = Tasks::default();
        let agent = crate::managed_sessions::random_session_id().unwrap();
        let scope = tasks.child_shell_scope(&agent, None);
        let output = CHILD_SHELL
            .scope(scope.owner(), async {
                tasks.receive_shell(Received {
                    id: crate::managed_sessions::random_session_id().unwrap(),
                    output: directory.path().join("output"),
                    respond: true,
                    ancestors: vec![agent],
                    git_history: None,
                    deadline_ms: 0,
                    directory: directory.path().to_owned(),
                    _receiver: receiver,
                });
                tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        if let Some(notice) = tasks.take_child_shell_notifications().pop() {
                            return notice;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap()
            })
            .await;
        assert!(output.contains("original Bash output"), "{output}");
        assert!(tasks.notifications().is_empty());
    }

    #[tokio::test]
    async fn a_carried_bash_releases_its_lease_at_the_original_background_deadline() {
        let directory = noa_code_tools::tempdir().unwrap();
        let receiver_path = directory.path().join("receiver");
        let receiver = private_file(&receiver_path).unwrap();
        let receiver = FileLock::exclusive(receiver).unwrap();
        let worker = private_file(&directory.path().join("worker.lock")).unwrap();
        let _worker = FileLock::exclusive(worker).unwrap();
        let deadline_ms = u64::try_from(UNIX_EPOCH.elapsed().unwrap().as_millis()).unwrap() - 1;
        let result = Received {
            id: crate::managed_sessions::random_session_id().unwrap(),
            output: directory.path().join("output"),
            respond: true,
            ancestors: Vec::new(),
            git_history: None,
            deadline_ms,
            directory: directory.path().to_owned(),
            _receiver: receiver,
        }
        .wait()
        .await;
        assert!(
            matches!(result.disposition, ToolDisposition::Completed(Some(output)) if output["backgroundTimedOut"] == true)
        );
        FileLock::try_exclusive(File::open(receiver_path).unwrap()).unwrap();
        assert!(directory.path().is_dir());
    }

    #[test]
    fn a_dropped_process_frees_its_owner_while_a_forked_child_still_holds_it() {
        let root = noa_code_tools::tempdir().unwrap();
        let directory = root.path().join("worker");
        fs::create_dir(&directory).unwrap();
        let owner = FileLock::exclusive(private_file(&directory.join("owner")).unwrap()).unwrap();
        let process = Process {
            directory: directory.clone(),
            _owner: owner,
            transferred: AtomicBool::new(true),
        };
        let child = crate::forked_child::ForkedChild::holding_descriptors();
        drop(process);
        let relocked = FileLock::try_exclusive(File::open(directory.join("owner")).unwrap());
        assert!(child.release().unwrap().success());
        relocked.unwrap();
    }

    #[test]
    fn a_dropped_receiver_frees_its_lease_while_a_forked_child_still_holds_it() {
        let directory = noa_code_tools::tempdir().unwrap();
        let receiver_path = directory.path().join("receiver");
        let receiver = private_file(&receiver_path).unwrap();
        let receiver = FileLock::exclusive(receiver).unwrap();
        let received = Received {
            id: crate::managed_sessions::random_session_id().unwrap(),
            output: directory.path().join("output"),
            respond: true,
            ancestors: Vec::new(),
            git_history: None,
            deadline_ms: 0,
            directory: directory.path().to_owned(),
            _receiver: receiver,
        };
        let child = crate::forked_child::ForkedChild::holding_descriptors();
        drop(received);
        let relocked = FileLock::try_exclusive(File::open(&receiver_path).unwrap());
        assert!(child.release().unwrap().success());
        relocked.unwrap();
    }
}
