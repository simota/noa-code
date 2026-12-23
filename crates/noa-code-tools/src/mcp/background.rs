use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use noa_code_core::ToolOutput;
use serde_json::Value;
use tokio::sync::watch;
use tokio::time::Instant;

pub type BackgroundWork = Pin<Box<dyn Future<Output = ToolOutput> + Send + 'static>>;
type ForegroundInterrupt = Pin<Box<dyn Future<Output = ()> + Send>>;

pub struct BackgroundCalls {
    threshold: Option<Duration>,
    tasks: TaskMode,
    eligible: fn() -> bool,
    foreground_interrupt: fn() -> ForegroundInterrupt,
    adopt: Arc<dyn Fn(String, RunningTool, BackgroundWork) -> ToolOutput + Send + Sync>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaskMode {
    Disabled,
    Foreground,
    Background,
}

#[derive(Clone)]
pub struct ServerTask {
    pub server: String,
    pub id: String,
    pub connection: Option<u64>,
}

tokio::task_local! {
    static POLICY: Option<Arc<BackgroundCalls>>;
    static CALL: RunningTool;
}

impl BackgroundCalls {
    pub fn new(
        threshold: Option<Duration>,
        tasks: TaskMode,
        eligible: fn() -> bool,
        foreground_interrupt: fn() -> ForegroundInterrupt,
        adopt: impl Fn(String, RunningTool, BackgroundWork) -> ToolOutput + Send + Sync + 'static,
    ) -> Self {
        Self {
            threshold,
            tasks,
            eligible,
            foreground_interrupt,
            adopt: Arc::new(adopt),
        }
    }

    pub async fn scope<T>(policy: Option<Arc<Self>>, work: impl Future<Output = T>) -> T {
        POLICY.scope(policy, work).await
    }

    pub(super) fn current() -> Option<Arc<Self>> {
        POLICY
            .try_with(|policy| {
                policy
                    .as_ref()
                    .filter(|policy| (policy.eligible)())
                    .cloned()
            })
            .ok()
            .flatten()
    }

    pub(super) async fn run(
        &self,
        name: String,
        call: RunningTool,
        work: impl Future<Output = ToolOutput> + Send + 'static,
    ) -> ToolOutput {
        let mut work: BackgroundWork = Box::pin(CALL.scope(call.clone(), work));
        let interrupted = (self.foreground_interrupt)();
        let interrupted = async {
            interrupted.await;
            let _ = call
                .state
                .subscribe()
                .wait_for(|activity| activity.server_task.is_some())
                .await;
        };
        tokio::select! {
            biased;
            result = &mut work => result,
            _ = call.ready_to_adopt(self.threshold) => {
                call.state.send_modify(|activity| activity.adopted = true);
                (self.adopt)(name, call.clone(), work)
            },
            _ = interrupted => {
                call.stop();
                work.await
            }
        }
    }

    pub(super) fn task_mode(&self) -> TaskMode {
        self.tasks
    }
}

#[derive(Clone)]
pub struct RunningTool {
    state: watch::Sender<Activity>,
    stopped: watch::Sender<Option<TaskStop>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TaskStop {
    Cancel,
    Detach,
}

#[derive(Default)]
struct Activity {
    started: Option<Instant>,
    eliciting: usize,
    progress: Option<String>,
    server_task: Option<ServerTask>,
    promote: bool,
    adopted: bool,
}

impl RunningTool {
    pub(super) fn adopted(&self) -> bool {
        self.state.borrow().adopted
    }

    pub(super) fn new() -> Self {
        Self {
            state: watch::Sender::new(Activity::default()),
            stopped: watch::Sender::new(None),
        }
    }

    pub(super) fn current() -> Option<Self> {
        CALL.try_with(Clone::clone).ok()
    }

    pub(super) async fn scope<T>(call: Self, work: impl Future<Output = T>) -> T {
        CALL.scope(call, work).await
    }

    pub fn restored(task: ServerTask) -> Self {
        let call = Self::new();
        call.state.send_modify(|activity| {
            activity.started = Some(Instant::now());
            activity.server_task = Some(task);
            activity.promote = true;
            activity.adopted = true;
        });
        call
    }

    pub(super) fn start(&self) {
        self.state.send_if_modified(|activity| {
            if activity.started.is_some() {
                return false;
            }
            activity.started = Some(Instant::now());
            true
        });
    }

    pub(super) fn waiting_for_input(&self) -> Eliciting {
        self.state.send_modify(|activity| activity.eliciting += 1);
        Eliciting(self.clone())
    }

    pub(super) fn report_progress(&self, params: &Value, amount: f64) {
        let message: String = params["message"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(256)
            .collect();
        let description = if !message.is_empty() {
            message
        } else if let Some(total) = params["total"].as_f64() {
            format!("{amount} / {total}")
        } else {
            format!("Progress {amount}")
        };
        self.state
            .send_modify(|activity| activity.progress = Some(description));
    }

    pub fn progress(&self) -> Option<String> {
        self.state.borrow().progress.clone()
    }

    pub fn elapsed(&self) -> Duration {
        self.state
            .borrow()
            .started
            .map_or(Duration::ZERO, |started| started.elapsed())
    }

    pub fn stop(&self) {
        self.stopped.send_replace(Some(TaskStop::Cancel));
    }

    pub fn detach(&self) {
        self.stopped.send_if_modified(|state| {
            if state.is_some() {
                return false;
            }
            *state = Some(TaskStop::Detach);
            true
        });
    }

    pub fn server_task_id(&self) -> Option<String> {
        self.state
            .borrow()
            .server_task
            .as_ref()
            .map(|task| task.id.clone())
    }

    pub fn persistent_task(&self) -> Option<ServerTask> {
        let activity = self.state.borrow();
        activity
            .server_task
            .clone()
            .filter(|task| activity.promote && task.connection.is_some())
    }

    pub fn is_background_server_task(&self) -> bool {
        self.state.borrow().promote
    }

    pub async fn until_persistent_task(&self) {
        let _ = self
            .state
            .subscribe()
            .wait_for(|activity| {
                activity.promote
                    && activity
                        .server_task
                        .as_ref()
                        .is_some_and(|task| task.connection.is_some())
            })
            .await;
    }

    pub(super) fn stop_reason(&self) -> Option<TaskStop> {
        *self.stopped.borrow()
    }

    pub fn detached(&self) -> bool {
        self.stop_reason() == Some(TaskStop::Detach)
    }

    pub(super) async fn server_accepted(&self, task: ServerTask, background: bool) {
        self.state.send_modify(|activity| {
            activity.server_task = Some(task);
            activity.promote = background;
        });
        if background {
            let _ = self
                .state
                .subscribe()
                .wait_for(|activity| activity.adopted)
                .await;
        }
    }

    pub fn report_task_status(&self, message: Option<&str>) {
        let message = message.map(|message| {
            message
                .chars()
                .filter(|ch| !ch.is_control())
                .take(256)
                .collect()
        });
        self.state
            .send_modify(|activity| activity.progress = message);
    }

    pub(super) async fn termination(&self) -> TaskStop {
        self.stopped
            .subscribe()
            .wait_for(Option::is_some)
            .await
            .expect("MCP task stop publisher")
            .expect("MCP task stop reason")
    }

    pub async fn until_stopped(&self) {
        self.termination().await;
    }

    async fn ready_to_adopt(&self, threshold: Option<Duration>) {
        let mut updates = self.state.subscribe();
        loop {
            let deadline = {
                let current = updates.borrow_and_update();
                if current.promote {
                    return;
                }
                current
                    .started
                    .filter(|_| current.eliciting == 0)
                    .zip(threshold)
                    .map(|(at, threshold)| at + threshold)
            };
            let Some(deadline) = deadline else {
                let _ = updates.changed().await;
                continue;
            };
            tokio::select! {
                biased;
                _ = updates.changed() => {}
                _ = tokio::time::sleep_until(deadline) => return,
            }
        }
    }
}

pub(super) struct Eliciting(RunningTool);

impl Drop for Eliciting {
    fn drop(&mut self) {
        self.0.state.send_modify(|activity| activity.eliciting -= 1);
    }
}

#[cfg(test)]
mod tests {
    use std::task::Poll;

    use super::*;

    #[tokio::test]
    async fn promotion_waits_for_dispatch_and_for_elicitation_to_finish() {
        let call = RunningTool::new();
        let ready = call.ready_to_adopt(Some(Duration::ZERO));
        tokio::pin!(ready);
        std::future::poll_fn(|cx| {
            assert!(ready.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        let waiting = call.waiting_for_input();
        call.start();
        std::future::poll_fn(|cx| {
            assert!(ready.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        drop(waiting);
        ready.await;
    }
}
