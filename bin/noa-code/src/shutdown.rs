use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use noa_code_agent::{Interrupt, SessionResume};
use noa_code_tools::hooks::BashActivity;

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod process_tree;

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub(crate) use process_tree::{BackgroundWorker, terminate_background_supervisor};

#[cfg(not(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub(crate) fn terminate_background_supervisor(_: u32, _: &str, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Verifying a supervisor for forced termination requires Linux pidfds.",
    ))
}

#[cfg(not(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
pub(crate) struct BackgroundWorker;

#[cfg(not(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
impl BackgroundWorker {
    pub(crate) fn identify(_: u32, _: &str, _: &str, _: &Path) -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Verifying a worker for forced termination requires Linux pidfds.",
        ))
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Verifying a worker for forced termination requires Linux pidfds.",
        ))
    }
}

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
static SIGNAL_PIPE: OnceLock<OwnedFd> = OnceLock::new();
static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn wake_on_signal(signal: i32) {
    unsafe extern "C" {
        fn write(fd: i32, buf: *const std::ffi::c_void, len: usize) -> isize;
    }
    let fd = SIGNAL_FD.load(Ordering::Relaxed);
    let byte = signal as u8;
    unsafe { write(fd, (&raw const byte).cast(), 1) };
}

pub fn listen() -> io::Result<tokio::net::unix::pipe::Receiver> {
    listen_for(&[SIGTERM])
}

pub(crate) struct EvalSignals(tokio::net::unix::pipe::Receiver);

impl EvalSignals {
    pub(crate) fn listen() -> io::Result<Self> {
        listen_for(&[SIGINT, SIGTERM]).map(Self)
    }

    pub(crate) async fn terminated(&mut self) -> io::Result<bool> {
        use tokio::io::AsyncReadExt;
        Ok(self.0.read_u8().await? == SIGTERM as u8)
    }
}

fn listen_for(signals: &[i32]) -> io::Result<tokio::net::unix::pipe::Receiver> {
    unsafe extern "C" {
        fn signal(number: i32, handler: extern "C" fn(i32)) -> usize;
    }
    let (sender, receiver) = tokio::net::unix::pipe::pipe()?;
    let sender = sender.into_nonblocking_fd()?;
    let fd = sender.as_raw_fd();
    SIGNAL_PIPE
        .set(sender)
        .map_err(|_| io::Error::other("Signal listener is already registered"))?;
    SIGNAL_FD.store(fd, Ordering::Relaxed);
    for &number in signals {
        if unsafe { signal(number, wake_on_signal) } == usize::MAX {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(receiver)
}

pub(crate) fn request_terminate(pid: u32) -> io::Result<()> {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    if unsafe { kill(pid as i32, SIGTERM) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) async fn stop_print_child(child: &mut tokio::process::Child) -> io::Result<ExitStatus> {
    if let Some(pid) = child.id()
        && let Err(error) = request_terminate(pid)
        && child.try_wait()?.is_none()
    {
        return Err(error);
    }
    match tokio::time::timeout(Duration::from_secs(4), child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            child.start_kill()?;
            child.wait().await
        }
    }
}

pub struct TerminatedProcesses(Vec<OwnedFd>);

impl TerminatedProcesses {
    pub fn prepare() {
        #[cfg(all(
            target_os = "linux",
            target_pointer_width = "64",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        if let Err(error) = process_tree::adopt_orphans() {
            eprintln!("noa-code: cannot adopt descendants orphaned during shutdown: {error}");
        }
    }

    pub fn signal_descendants() -> io::Result<Self> {
        Self::signal_pass().map(Self)
    }

    fn signal_pass() -> io::Result<Vec<OwnedFd>> {
        #[cfg(all(
            target_os = "linux",
            target_pointer_width = "64",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            process_tree::terminate_descendants()
        }
        #[cfg(not(all(
            target_os = "linux",
            target_pointer_width = "64",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        {
            Ok(Vec::new())
        }
    }

    pub async fn wait(self) -> io::Result<()> {
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut processes = self.0;
            loop {
                for process in processes {
                    let fd = unsafe {
                        tokio::io::unix::AsyncFd::register_with_interest(
                            process,
                            tokio::io::Interest::READABLE,
                        )
                    }?;
                    drop(fd.readable().await?);
                }
                processes = Self::signal_pass()?;
                if processes.is_empty() {
                    return Ok(());
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "descendants did not stop in time"))?
    }
}

#[derive(Clone, Default)]
pub struct Recording(Arc<ActiveTurns>);

#[derive(Default)]
struct ActiveTurns {
    turns: Mutex<BTreeMap<PathBuf, BashActivity>>,
    terminated: Interrupt,
}

pub struct Turn<'a> {
    recording: &'a Recording,
    path: PathBuf,
    pub activity: BashActivity,
}

impl Recording {
    pub fn begin(&self, path: &Path) -> Option<Turn<'_>> {
        let mut turns = self.0.turns.lock().expect("active print turns");
        if self.0.terminated.requested() {
            return None;
        }
        let activity = BashActivity::default();
        turns.insert(path.to_owned(), activity.clone());
        Some(Turn {
            recording: self,
            path: path.to_owned(),
            activity,
        })
    }

    pub fn terminate(&self) -> Vec<TerminatedTurn> {
        let turns = self.0.turns.lock().expect("active print turns");
        let interrupted = turns
            .iter()
            .map(|(path, activity)| TerminatedTurn {
                path: path.clone(),
                bash_killed: activity.foreground_running(),
            })
            .collect();
        self.0.terminated.request();
        interrupted
    }

    pub async fn until_terminated<F: Future>(&self, work: F) -> Option<F::Output> {
        self.0.terminated.until(work).await
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.recording
            .0
            .turns
            .lock()
            .expect("active print turns")
            .remove(&self.path);
    }
}

pub struct TerminatedTurn {
    path: PathBuf,
    bash_killed: bool,
}

impl TerminatedTurn {
    pub fn record(self) -> std::io::Result<()> {
        SessionResume::open(&self.path)?.record_termination(self.bash_killed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn termination_records_every_active_transcript_and_cancels_pending_turns() {
        let recording = Recording::default();
        let done = recording.begin(Path::new("done.jsonl")).unwrap();
        let _main = recording.begin(Path::new("main.jsonl")).unwrap();
        let _subagent = recording.begin(Path::new("agent.jsonl")).unwrap();
        drop(done);
        let interrupted = recording.terminate();
        let paths: Vec<_> = interrupted.iter().map(|turn| turn.path.as_path()).collect();
        assert_eq!(paths, [Path::new("agent.jsonl"), Path::new("main.jsonl")]);
        assert!(recording.begin(Path::new("new.jsonl")).is_none());
        assert!(
            recording
                .until_terminated(std::future::pending::<()>())
                .await
                .is_none()
        );
    }
}
