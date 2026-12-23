use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use noa_code_core::ToolOutput;

use crate::{BashProcess, BashProcessResult};

use super::ShellOutput;

tokio::task_local! {
    static BASH_OBSERVER: Option<Arc<dyn BashObserver>>;
    static BASH_PERMISSION_DENIAL: BashPermissionDenial;
    static BACKGROUND_BASH_RUNNER: Arc<dyn BackgroundBashRunner>;
    static GIT_REF_TRACE: (io::PipeWriter, bool);
    static BASH_ACTIVITY: Option<BashActivity>;
}

type BashPermissionDenial = Box<dyn Fn(&Path, &str) + Send + Sync>;

pub async fn with_bash_permission_denials<T>(
    record: impl Fn(&Path, &str) + Send + Sync + 'static,
    work: impl Future<Output = T>,
) -> T {
    BASH_PERMISSION_DENIAL.scope(Box::new(record), work).await
}

pub(crate) fn observe_bash_permission_denial(cwd: &Path, command: &str) {
    let _ = BASH_PERMISSION_DENIAL.try_with(|record| record(cwd, command));
}

pub type BashRun<'a> = std::pin::Pin<Box<dyn Future<Output = ToolOutput> + Send + 'a>>;

#[async_trait]
pub trait BashObserver: Send + Sync {
    async fn run(&self, cwd: &Path, command: &str, work: BashRun<'_>) -> ToolOutput;
}

#[async_trait]
pub trait BackgroundBashRunner: Send + Sync {
    fn supports_git_trace(&self) -> bool {
        false
    }

    async fn run(&self, process: BashProcess, output: Option<ShellOutput>) -> BashProcessResult;
}

pub async fn with_background_bash_runner<T>(
    runner: Arc<dyn BackgroundBashRunner>,
    work: impl Future<Output = T>,
) -> T {
    BACKGROUND_BASH_RUNNER.scope(runner, work).await
}

pub(crate) fn background_bash_runner() -> Option<Arc<dyn BackgroundBashRunner>> {
    BACKGROUND_BASH_RUNNER.try_with(Arc::clone).ok()
}

pub fn bash_observer() -> Option<Arc<dyn BashObserver>> {
    BASH_OBSERVER.try_with(Clone::clone).ok().flatten()
}

pub async fn with_bash_observer<T>(
    observer: Option<Arc<dyn BashObserver>>,
    work: impl Future<Output = T>,
) -> T {
    BASH_OBSERVER.scope(observer, work).await
}

pub(crate) async fn observe_bash(
    cwd: &Path,
    command: &str,
    plain_environment: bool,
    work: BashRun<'_>,
) -> ToolOutput {
    if plain_environment && let Some(observer) = bash_observer() {
        observer.run(cwd, command, work).await
    } else {
        work.await
    }
}

pub async fn with_git_ref_trace<T>(
    writer: io::PipeWriter,
    trace_push: bool,
    work: impl Future<Output = T>,
) -> T {
    GIT_REF_TRACE.scope((writer, trace_push), work).await
}

pub(crate) fn git_ref_trace() -> Option<(io::PipeWriter, bool)> {
    GIT_REF_TRACE
        .try_with(|(writer, trace_push)| Some((writer.try_clone().ok()?, *trace_push)))
        .ok()?
}

#[derive(Clone, Default)]
pub struct BashActivity(Arc<Mutex<std::sync::Weak<ActiveBash>>>);

pub(crate) struct ActiveBash(Option<ShellOutput>);

impl BashActivity {
    pub fn foreground_running(&self) -> bool {
        self.0
            .lock()
            .expect("Bash activity")
            .upgrade()
            .is_some_and(|active| !active.0.as_ref().is_some_and(ShellOutput::backgrounded))
    }
}

pub async fn with_bash_activity<T>(
    activity: Option<BashActivity>,
    work: impl Future<Output = T>,
) -> T {
    BASH_ACTIVITY.scope(activity, work).await
}

pub(crate) fn record_bash_activity(output: Option<&ShellOutput>) -> Option<Arc<ActiveBash>> {
    BASH_ACTIVITY
        .try_with(|activity| {
            activity.as_ref().map(|activity| {
                let active = Arc::new(ActiveBash(output.cloned()));
                *activity.0.lock().expect("Bash activity") = Arc::downgrade(&active);
                active
            })
        })
        .ok()
        .flatten()
}
