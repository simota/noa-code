use std::collections::BTreeSet;

use super::memory_pressure::os_critical_memory_pressure;
use super::{Data, Event, McpCleanup, Tasks};
use crate::mcp::tasks as mcp_tasks;

impl Tasks {
    pub fn has_running_tasks(&self) -> bool {
        !self
            .0
            .data
            .lock()
            .expect("background tasks")
            .running
            .is_empty()
    }

    pub(crate) fn task_is_running(&self, id: &str) -> bool {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .running
            .contains_key(id)
    }

    pub(crate) async fn stop_tasks_and_wait(&self, ids: &[String]) {
        {
            let data = self.0.data.lock().expect("background tasks");
            for job in ids.iter().filter_map(|id| data.running.get(id)) {
                job.interrupt.request();
            }
        }
        self.wait_until(|data| ids.iter().all(|id| !data.running.contains_key(id)))
            .await;
    }

    pub(crate) fn can_idle_retire(&self) -> bool {
        let quiet = {
            let data = self.0.data.lock().expect("background tasks");
            data.running.is_empty()
                && data.foreground_agents.is_empty()
                && data.async_hooks.is_empty()
                && data.async_hook_context.is_empty()
                && data.events.is_empty()
                && data.notifications.is_empty()
                && data.approvals.is_empty()
        };
        quiet && !self.schedules().has_jobs()
    }

    pub(crate) fn has_running_agents(&self) -> bool {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .has_running_agents()
    }

    pub async fn wait_for_report(&self) -> bool {
        let idle_since = std::time::Instant::now();
        loop {
            let changed = self.0.changed.notified();
            {
                let data = self.0.data.lock().expect("background tasks");
                if data
                    .notifications
                    .iter()
                    .any(|notification| notification.child_shell.is_none())
                {
                    return true;
                }
                if !data.running.values().any(|job| job.child_shell.is_none()) {
                    return false;
                }
            }
            tokio::select! {
                () = changed => {}
                () = tokio::time::sleep(std::time::Duration::from_secs(60)) => {
                    self.reap_idle_shells_under_pressure(
                        idle_since.elapsed(),
                        false,
                        os_critical_memory_pressure(),
                        self.pressure_reap_disabled(),
                    );
                }
            }
        }
    }

    pub(super) fn cancel(&self, mcp: McpCleanup) {
        let mut data = self.0.data.lock().expect("background tasks");
        for job in data.running.values() {
            if matches!(mcp, McpCleanup::Keep | McpCleanup::Switch)
                && job
                    .mcp
                    .as_ref()
                    .is_some_and(|task| task.call.persistent_task().is_some())
            {
                continue;
            }
            job.interrupt.request();
            if let Some(call) = &job.mcp {
                if matches!(mcp, McpCleanup::Detach | McpCleanup::Switch)
                    && call.call.server_task_id().is_some()
                {
                    call.call.detach();
                } else {
                    call.forget();
                    call.call.stop();
                }
            }
        }
        for agent in data.foreground_agents.values() {
            agent.job.interrupt.request();
        }
        for (hook, _) in data.async_hooks.values() {
            hook.request();
        }
        data.approvals.clear();
    }

    pub async fn cancel_and_wait(&self) {
        self.cancel(McpCleanup::Cancel);
        self.wait_until(|data| data.running.is_empty() && data.async_hooks.is_empty())
            .await;
    }

    pub async fn exit_and_wait(&self) {
        self.cancel(McpCleanup::Detach);
        self.wait_until(|data| data.running.is_empty() && data.async_hooks.is_empty())
            .await;
    }

    pub(crate) async fn wait_for_task(&self, id: &str) {
        self.wait_until(|data| !data.running.contains_key(id)).await;
    }

    pub(super) async fn wait_until(&self, ready: impl Fn(&Data) -> bool) {
        loop {
            let changed = self.0.changed.notified();
            if ready(&self.0.data.lock().expect("background tasks")) {
                return;
            }
            changed.await;
        }
    }

    pub async fn reset(&self) {
        self.cancel_and_wait().await;
        self.schedules().clear();
        self.checklist().clear();
        *self.0.data.lock().expect("background tasks") = Data::default();
    }

    pub(super) async fn stop_for_conversation_change(&self, cleanup: McpCleanup) {
        self.cancel(cleanup);
        self.wait_until(|data| {
            data.async_hooks.is_empty()
                && data.running.values().all(|job| {
                    job.mcp
                        .as_ref()
                        .is_some_and(|task| task.call.persistent_task().is_some())
                })
        })
        .await;
    }

    pub(crate) async fn reset_conversation(&self) {
        self.stop_for_conversation_change(McpCleanup::Keep).await;
        self.schedules().clear();
        self.checklist().clear();
        let mut data = self.0.data.lock().expect("background tasks");
        let running = std::mem::take(&mut data.running);
        let notifications = data
            .notifications
            .extract_if(.., |notice| mcp_tasks::delivered_id(&notice.text).is_some())
            .collect::<Vec<_>>();
        let retained: BTreeSet<_> = running
            .keys()
            .map(String::as_str)
            .chain(
                notifications
                    .iter()
                    .filter_map(|notice| mcp_tasks::delivered_id(&notice.text)),
            )
            .collect();
        let events = data
            .events
            .extract_if(.., |event| {
                let sdk = match event {
                    Event::Started(sdk) | Event::Progress(sdk) | Event::Finished { sdk } => sdk,
                    _ => return false,
                };
                sdk["task_id"]
                    .as_str()
                    .is_some_and(|id| retained.contains(id))
            })
            .collect();
        *data = Data {
            running,
            notifications,
            events,
            mcp_deliveries: std::mem::take(&mut data.mcp_deliveries),
            ..Data::default()
        };
    }
}
