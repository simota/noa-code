use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use super::{AbortedToolCall, RunningTool};

pub(super) type PendingProgress = Arc<std::sync::Mutex<BTreeMap<u64, ProgressRegistration>>>;

pub(super) struct ProgressRegistration {
    pub(super) clock: watch::Sender<ProgressUpdate>,
    pub(super) background: Option<RunningTool>,
}

#[derive(Clone, Copy)]
pub(super) struct ProgressUpdate {
    pub(super) amount: Option<f64>,
    pub(super) at: tokio::time::Instant,
    pub(super) paused: bool,
}

pub(super) struct ToolProgress {
    pending: PendingProgress,
    token: u64,
    updates: watch::Receiver<ProgressUpdate>,
}

impl ToolProgress {
    pub(super) fn start(
        pending: &PendingProgress,
        token: u64,
        background: Option<RunningTool>,
    ) -> Self {
        let (sender, updates) = watch::channel(ProgressUpdate {
            amount: None,
            at: tokio::time::Instant::now(),
            paused: false,
        });
        pending.lock().expect("MCP tool progress").insert(
            token,
            ProgressRegistration {
                clock: sender,
                background,
            },
        );
        Self {
            pending: pending.clone(),
            token,
            updates,
        }
    }

    pub(super) async fn wait<T>(
        &mut self,
        idle: Option<Duration>,
        request: impl Future<Output = io::Result<T>>,
    ) -> io::Result<T> {
        tokio::pin!(request);
        loop {
            let latest = *self.updates.borrow_and_update();
            tokio::select! {
                biased;
                result = &mut request => return result,
                _ = self.updates.changed() => {}
                _ = async {
                    if let Some(idle) = idle {
                        tokio::time::sleep_until(latest.at + idle).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                }, if !latest.paused => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        AbortedToolCall { stopped: false, cancelled: false },
                    ));
                }
            }
        }
    }
}

pub(super) struct PausedProgress(pub(super) watch::Sender<ProgressUpdate>);

impl Drop for PausedProgress {
    fn drop(&mut self) {
        self.0.send_modify(|update| {
            update.at = tokio::time::Instant::now();
            update.paused = false;
        });
    }
}

impl Drop for ToolProgress {
    fn drop(&mut self) {
        self.pending
            .lock()
            .expect("MCP tool progress")
            .remove(&self.token);
    }
}
