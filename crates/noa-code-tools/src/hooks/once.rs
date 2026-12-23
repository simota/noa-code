use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

#[derive(Clone, Debug, Default)]
pub struct HookOnce(Arc<HookOnceState>);

#[derive(Debug, Default)]
struct HookOnceState {
    completed: AtomicBool,
    execution: tokio::sync::Mutex<()>,
}

impl PartialEq for HookOnce {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for HookOnce {}

impl HookOnce {
    pub fn completed(&self) -> bool {
        self.0.completed.load(Ordering::Acquire)
    }

    pub fn reset(&self) {
        self.0.completed.store(false, Ordering::Release);
    }

    pub async fn run<T>(
        once: Option<&Self>,
        work: impl Future<Output = T>,
        succeeded: impl FnOnce(&T) -> bool,
    ) -> Option<T> {
        let Some(once) = once else {
            return Some(work.await);
        };
        let _execution = once.0.execution.lock().await;
        if once.completed() {
            return None;
        }
        let result = work.await;
        once.0
            .completed
            .store(succeeded(&result), Ordering::Release);
        Some(result)
    }

    pub fn accepts_response(event: &str, response: &Value) -> bool {
        let specific = &response["hookSpecificOutput"];
        response["decision"] != "block"
            && response["continue"] != false
            && specific["permissionDecision"] != "deny"
            && specific["decision"]["behavior"] != "deny"
            && (event != "PreSkillShellCommand"
                || (!matches!(
                    specific["permissionDecision"].as_str(),
                    Some("ask" | "defer")
                ) && specific.get("updatedInput").is_none()))
    }
}
