use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;

tokio::task_local! {
    static SHELL_DIRECTORY: Option<Arc<dyn ShellDirectory>>;
    static SHELL_OUTPUT: ShellOutput;
}

type ShellWriter = dyn Fn(&str) -> io::Result<()> + Send + Sync;
type TimeoutDecision =
    dyn Fn() -> std::pin::Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync;

#[derive(Clone)]
pub struct ShellOutput {
    pub(crate) write: Arc<ShellWriter>,
    backgrounded: Arc<AtomicBool>,
    separate_streams: bool,
    write_stderr: bool,
    timeout: Option<Arc<TimeoutDecision>>,
}

impl ShellOutput {
    pub fn new(
        write: impl Fn(&str) -> io::Result<()> + Send + Sync + 'static,
        backgrounded: Arc<AtomicBool>,
    ) -> Self {
        Self {
            write: Arc::new(write),
            backgrounded,
            separate_streams: true,
            write_stderr: true,
            timeout: None,
        }
    }

    pub fn backgrounded(&self) -> bool {
        self.backgrounded.load(Ordering::Acquire)
    }

    pub fn with_combined_streams(mut self) -> Self {
        self.separate_streams = false;
        self
    }

    pub fn stdout_only(mut self) -> Self {
        self.write_stderr = false;
        self
    }

    pub(crate) fn writes_stderr(&self) -> bool {
        self.write_stderr
    }

    pub fn with_timeout_signal(self, signal: impl Fn() + Send + Sync + 'static) -> Self {
        self.with_timeout_decision(move || {
            signal();
            std::future::ready(true)
        })
    }

    pub fn with_timeout_decision<F: Future<Output = bool> + Send + 'static>(
        mut self,
        decide: impl Fn() -> F + Send + Sync + 'static,
    ) -> Self {
        self.timeout = Some(Arc::new(move || Box::pin(decide())));
        self
    }

    pub(crate) fn separate_streams(&self) -> bool {
        self.separate_streams
    }

    pub async fn continue_after_timeout(&self) -> bool {
        if self.backgrounded() {
            return true;
        }
        match &self.timeout {
            Some(decide) => decide().await,
            None => false,
        }
    }
}

pub async fn with_shell_output<T>(output: ShellOutput, work: impl Future<Output = T>) -> T {
    SHELL_OUTPUT.scope(output, work).await
}

pub(crate) fn shell_output() -> Option<ShellOutput> {
    SHELL_OUTPUT.try_with(Clone::clone).ok()
}

#[async_trait]
pub trait ShellDirectory: Send + Sync {
    fn current(&self) -> Option<PathBuf>;
    async fn changed(&self, old: &Path, new: &Path);
}

pub async fn with_shell_directory<T>(
    directory: Option<Arc<dyn ShellDirectory>>,
    work: impl Future<Output = T>,
) -> T {
    SHELL_DIRECTORY.scope(directory, work).await
}

pub fn shell_directory() -> Option<Arc<dyn ShellDirectory>> {
    SHELL_DIRECTORY.try_with(Clone::clone).ok().flatten()
}
