use std::fs::{self, File};
use std::io::{self, Seek, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use noa_code_core::file_lock::{FileLock, LockError};
use noa_code_tools::ClaudePermissionMode;

use crate::{
    managed_sessions, providers, scheduled_tasks::Cron, settings, shutdown, tui::safe_text,
};

use super::{Instance, POLL, lock_held, open_lock, stable_hash};

pub(super) struct Task {
    pub id: String,
    pub cron: Cron,
    pub prompt: String,
    pub directory: PathBuf,
    pub model: Option<String>,
    pub permission_mode: ClaudePermissionMode,
}

pub(super) struct Group {
    pub limit: usize,
    pub tasks: Vec<Task>,
}

struct Entry {
    task: Task,
    added_at: i64,
    pending: Option<i64>,
}

struct GroupState {
    limit: usize,
    entries: Vec<Entry>,
}

#[derive(Default)]
pub(super) struct Schedules {
    groups: Vec<GroupState>,
    running: Vec<Running>,
    last_minute: Option<i64>,
}

struct Running {
    group: usize,
    id: String,
    session: String,
    child: Option<Child>,
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child
            && child.try_wait().ok().flatten().is_none()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Schedules {
    pub(super) fn replace(&mut self, groups: Vec<Group>, relative_to: &Path, epoch: i64) {
        let mut previous = std::mem::take(&mut self.groups).into_iter();
        self.groups = groups
            .into_iter()
            .map(|group| {
                let previous = previous.next();
                GroupState {
                    limit: group.limit,
                    entries: group
                        .tasks
                        .into_iter()
                        .map(|mut task| {
                            if task.directory.is_relative() {
                                task.directory = relative_to.join(&task.directory);
                            }
                            let existing = previous.as_ref().and_then(|group| {
                                group
                                    .entries
                                    .iter()
                                    .find(|entry| same_task(&entry.task, &task))
                            });
                            Entry {
                                added_at: existing
                                    .map_or(epoch.div_euclid(60), |entry| entry.added_at),
                                pending: existing.and_then(|entry| entry.pending),
                                task,
                            }
                        })
                        .collect(),
                }
            })
            .collect();
    }

    pub(super) fn configured(&self) -> usize {
        self.groups.iter().map(|group| group.entries.len()).sum()
    }

    pub(super) fn running(&self) -> bool {
        !self.running.is_empty()
    }

    fn enqueue(&mut self, epoch: i64) {
        let minute = epoch.div_euclid(60);
        if self.last_minute.is_some_and(|last| minute <= last) {
            return;
        }
        let Some(clock) = crate::wall_clock::local(epoch) else {
            return;
        };
        self.last_minute = Some(minute);
        for (group, state) in self.groups.iter_mut().enumerate() {
            for entry in &mut state.entries {
                if minute > entry.added_at
                    && entry.task.cron.matches(&clock)
                    && !self
                        .running
                        .iter()
                        .any(|run| run.group == group && run.id == entry.task.id)
                {
                    entry.pending.get_or_insert(minute);
                }
            }
        }
    }

    pub(super) fn poll(
        &mut self,
        instance: &Instance,
        epoch: i64,
        log: &mut File,
    ) -> io::Result<()> {
        self.reap(log)?;
        self.enqueue(epoch);
        for (group, state) in self.groups.iter_mut().enumerate() {
            let mut pending: Vec<_> = state
                .entries
                .iter_mut()
                .filter(|entry| entry.pending.is_some())
                .collect();
            if pending.is_empty() {
                continue;
            }
            let active = active_in_group(instance, group)?;
            let mut available = state.limit.saturating_sub(active);
            pending.sort_by_key(|entry| entry.pending);
            for entry in pending {
                if available == 0 {
                    break;
                }
                entry.pending = None;
                let label = safe_text(&entry.task.id);
                match spawn(instance, group, &entry.task, log) {
                    Ok(Some(run)) => {
                        writeln!(
                            log,
                            "Scheduled task {label:?} started as session {}.",
                            run.session
                        )?;
                        self.running.push(run);
                        available -= 1;
                    }
                    Ok(None) => writeln!(log, "Scheduled task {label:?} is already running.")?,
                    Err(error) => writeln!(log, "Cannot start scheduled task {label:?}: {error}")?,
                }
            }
        }
        Ok(())
    }

    fn reap(&mut self, log: &mut File) -> io::Result<()> {
        let mut index = 0;
        while let Some(run) = self.running.get_mut(index) {
            if let Some(status) = run
                .child
                .as_mut()
                .expect("running scheduled task")
                .try_wait()?
            {
                writeln!(
                    log,
                    "Scheduled task {:?} (session {}) exited with {status}.",
                    safe_text(&run.id),
                    run.session
                )?;
                self.running.swap_remove(index);
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    pub(super) fn stop(&mut self, keep_workers: bool, log: &mut File) -> io::Result<()> {
        if keep_workers {
            for mut run in self.running.drain(..) {
                run.child.take();
            }
            return Ok(());
        }
        self.reap(log)?;
        for run in &mut self.running {
            let child = run.child.as_mut().expect("running scheduled task");
            if let Err(error) = shutdown::request_terminate(child.id())
                && child.try_wait()?.is_none()
            {
                return Err(error);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        while self.running() && Instant::now() < deadline {
            self.reap(log)?;
            if self.running() {
                std::thread::sleep(POLL);
            }
        }
        self.running.clear();
        Ok(())
    }
}

fn same_task(previous: &Task, current: &Task) -> bool {
    previous.id == current.id
        && previous.cron.expression == current.cron.expression
        && previous.prompt == current.prompt
        && previous.directory == current.directory
        && previous.model == current.model
        && previous.permission_mode == current.permission_mode
}

fn active_in_group(instance: &Instance, group: usize) -> io::Result<usize> {
    let prefix = format!("scheduled-{group}-");
    let mut active = 0;
    for entry in fs::read_dir(&instance.directory)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(&prefix))
            && lock_held(&entry.path())?
        {
            active += 1;
        }
    }
    Ok(active)
}

fn spawn(
    instance: &Instance,
    group: usize,
    task: &Task,
    log: &File,
) -> io::Result<Option<Running>> {
    let lock = open_lock(&instance.path(&format!(
        "scheduled-{group}-{:016x}",
        stable_hash(task.id.as_bytes())
    )))?;
    let lock = match FileLock::try_exclusive(lock) {
        Ok(lock) => lock,
        Err(LockError::Held(_)) => return Ok(None),
        Err(LockError::Failed(error)) => return Err(error),
    };
    let cwd = crate::working_directory(Some(&task.directory))?;
    if !settings::workspace_trusted(&cwd, Some(&instance.config)) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Workspace not trusted for scheduled tasks.",
        ));
    }
    let session = managed_sessions::random_session_id()?;
    let input = instance.path(&format!("scheduled-input-{session}"));
    let mut prompt = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&input)?;
    fs::remove_file(input)?;
    prompt.write_all(task.prompt.as_bytes())?;
    prompt.rewind()?;

    let mut command =
        crate::process_wrapper::std_command(&crate::background_sessions::host_executable()?)?;
    command
        .current_dir(&cwd)
        .args(["--print", "--session-id", &session])
        .arg(format!("--name={}", task.id))
        .args(["--permission-mode", task.permission_mode.name()])
        .arg(format!("--daemon-schedule-lease={}", lock.as_raw_fd()))
        .env_remove("NOA_RESULT")
        .stdin(Stdio::from(prompt))
        .stdout(Stdio::null())
        .stderr(log.try_clone()?);
    if let Some(model) = &task.model {
        command.arg(format!("--model={model}"));
    }
    if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|value| !value.is_empty()) {
        command.env("CLAUDE_CONFIG_DIR", &instance.config);
    }
    let gateway = providers::ShellGateway::capture();
    let same_directory = std::env::current_dir()?.canonicalize()? == cwd;
    providers::ShellGateway::scope_cloud_environment(
        gateway.as_ref(),
        same_directory,
        &mut command,
    );
    if gateway.is_some() && !same_directory {
        providers::scope_background_gateway(&mut command, &cwd, false);
    }
    let lock = lock.into_inherited();
    unsafe {
        command.pre_exec(move || crate::workspace_move::set_descriptor_flags(lock.as_raw_fd(), 0))
    };
    let child = command.spawn()?;
    Ok(Some(Running {
        group,
        id: task.id.clone(),
        session,
        child: Some(child),
    }))
}

pub(crate) fn prepare_worker(descriptor: i32, bare: bool) -> Result<(), String> {
    crate::workspace_move::set_descriptor_flags(descriptor, crate::workspace_move::FD_CLOEXEC)
        .map_err(|error| format!("Cannot receive scheduled task lease: {error}"))?;
    let cwd = crate::working_directory(None).map_err(|error| error.to_string())?;
    let config = crate::claude_config_dir();
    if !settings::workspace_trusted(&cwd, config.as_deref()) {
        return Err("Workspace not trusted for scheduled tasks.".into());
    }
    let settings = settings::Settings::load(
        &cwd,
        config.as_deref(),
        noa_code_agent::InstructionSources::ALL,
        None,
    )?;
    if bare || !settings.schedules_enabled() {
        return Err("Scheduled tasks are disabled for this workspace.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(prompt: &str) -> Group {
        Group {
            limit: 1,
            tasks: vec![Task {
                id: "fixture".into(),
                cron: Cron::parse("* * * * *").unwrap(),
                prompt: prompt.into(),
                directory: "project".into(),
                model: None,
                permission_mode: ClaudePermissionMode::DontAsk,
            }],
        }
    }

    #[test]
    fn reloads_preserve_pending_unchanged_tasks_without_replaying_the_minute() {
        let start = 1_800_000_000;
        let mut schedules = Schedules::default();
        let root = Path::new("/configuration");
        schedules.replace(vec![group("first")], root, start);
        schedules.enqueue(start);
        assert_eq!(schedules.groups[0].entries[0].pending, None);

        schedules.enqueue(start + 60);
        let first_minute = Some(start / 60 + 1);
        assert_eq!(schedules.groups[0].entries[0].pending, first_minute);
        schedules.enqueue(start + 180);
        assert_eq!(schedules.groups[0].entries[0].pending, first_minute);

        schedules.replace(vec![group("first")], root, start + 183);
        let entry = &mut schedules.groups[0].entries[0];
        assert_eq!(entry.pending, first_minute);
        assert_eq!(entry.task.directory, root.join("project"));
        entry.pending = None;
        schedules.enqueue(start + 183);
        schedules.enqueue(start + 120);
        assert_eq!(schedules.groups[0].entries[0].pending, None);

        schedules.replace(vec![group("changed")], root, start + 239);
        schedules.enqueue(start + 240);
        assert_eq!(schedules.groups[0].entries[0].pending, Some(start / 60 + 4));
        schedules.replace(Vec::new(), root, start + 241);
        assert_eq!(schedules.configured(), 0);
    }
}
