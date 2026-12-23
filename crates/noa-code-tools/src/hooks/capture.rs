use std::future::Future;
use std::process::ExitStatus;
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::Notify;
use tokio::time::Instant;

tokio::task_local! {
    static COMMAND_CAPTURE: Arc<CommandCapture>;
}

#[derive(Default)]
pub struct CommandCapture {
    pub(super) stdout: Mutex<Vec<u8>>,
    pub(super) stderr: Mutex<Vec<u8>>,
    started: OnceLock<Instant>,
    starting: Notify,
    pub(super) status: OnceLock<ExitStatus>,
}

pub(super) fn active_capture() -> Option<Arc<CommandCapture>> {
    COMMAND_CAPTURE.try_with(Arc::clone).ok()
}

impl CommandCapture {
    pub async fn observe<T>(self: &Arc<Self>, work: impl Future<Output = T>) -> T {
        COMMAND_CAPTURE.scope(self.clone(), work).await
    }

    pub fn started_at(&self) -> Option<Instant> {
        self.started.get().copied()
    }

    pub async fn wait_started(&self) {
        let starting = self.starting.notified();
        if self.started_at().is_none() {
            starting.await;
        }
    }

    pub fn status(&self) -> Option<ExitStatus> {
        self.status.get().copied()
    }

    pub(super) fn begin(&self) {
        self.started.get_or_init(Instant::now);
        self.starting.notify_waiters();
    }

    pub fn text(&self) -> (String, String) {
        let decode = |stream: &Mutex<Vec<u8>>| {
            String::from_utf8_lossy(&stream.lock().expect("hook stream")).into_owned()
        };
        (decode(&self.stdout), decode(&self.stderr))
    }
}
