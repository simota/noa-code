mod concurrency;
mod configuration;
mod discovery;
mod registry;
mod schema_checks;
mod tool;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::prompts::prompt_triggers_workflow;
use super::runner::PrefixStagger;
use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::time::Instant;

#[derive(Default)]
struct MockWorkflowExecutor {
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    fail_on: Option<String>,
    api_error_on: Option<String>,
    always_stall: bool,
    dropped: Arc<AtomicUsize>,
}

struct DropProbe(Arc<AtomicUsize>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl runtime::WorkflowAgentExecutor for MockWorkflowExecutor {
    fn run_agent(
        &self,
        spec: runtime::AgentCallSpec,
        _interrupt: noa_code_agent::Interrupt,
        stagger_role: StaggerRole,
    ) -> std::pin::Pin<
        Box<
            dyn Future<Output = Result<runtime::AgentCallOutcome, runtime::AgentCallError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            stagger_role.notify_response_started().await;
            self.calls.lock().unwrap().push(spec.prompt.clone());
            if self.always_stall {
                return Err(runtime::AgentCallError::Stalled);
            }
            if spec.prompt.starts_with("slow") {
                let _probe = DropProbe(self.dropped.clone());
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            if let Some(delay) = spec.prompt.strip_prefix("item-") {
                let delay = delay.parse::<u64>().unwrap() * 7 % 5;
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            if self
                .api_error_on
                .as_deref()
                .is_some_and(|needle| spec.prompt.contains(needle))
            {
                return Err(runtime::AgentCallError::ApiError("overloaded".into()));
            }
            if self
                .fail_on
                .as_deref()
                .is_some_and(|needle| spec.prompt.contains(needle))
            {
                return Err(runtime::AgentCallError::Failed("mock failure".into()));
            }
            Ok(runtime::AgentCallOutcome {
                value: json!(format!("done:{}", spec.prompt)),
                tokens: 200,
                tool_calls: Vec::new(),
            })
        })
    }
}

fn options(script: &str) -> runtime::LaunchOptions {
    runtime::LaunchOptions {
        script: script.into(),
        script_path: None,
        args: None,
        resume_from_run_id: None,
        max_concurrent: 16,
        prefix_stagger: Duration::ZERO,
        size_guideline: SizeGuideline::Medium,
        size_guideline_explicit: false,
        ultracode: false,
        storage_dir: None,
        cwd: std::env::temp_dir(),
        default_model: "claude-sonnet-5-5".into(),
        default_effort: "medium".into(),
    }
}

async fn finished(registry: &runtime::WorkflowRegistry, id: &str) -> runtime::RunSnapshot {
    for _ in 0..400 {
        if let Some(snapshot) = registry.get(id).filter(|snap| !snap.status.is_live()) {
            return snapshot;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "workflow {id} did not finish: {:?}",
        registry.get(id).map(|snap| snap.status)
    );
}
