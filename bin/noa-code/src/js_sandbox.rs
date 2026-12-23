mod code_mode_body;
mod imports;
mod preludes;
mod process_limits;
mod supervisor;
#[cfg(test)]
mod tests;
mod worker;
mod workflow_script;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::Interrupt;
use serde_json::{Value, json};

use code_mode_body::prepare_code_mode_async_body;
use supervisor::run_sandboxed;
pub(crate) use worker::worker_main;
pub(crate) use workflow_script::parse_workflow_script;

const INTERRUPTED: &str = "JavaScript execution was interrupted.";
const TIMED_OUT: &str = "JavaScript execution timed out.";
pub(crate) const DEFAULT_MEMORY_LIMIT: usize = 1 << 30;
pub(crate) const CODE_MODE_MAX_CONCURRENT_CALLS: usize = 10;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkflowMeta {
    pub name: String,
    pub description: String,
    pub phases: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedWorkflow {
    pub meta: WorkflowMeta,
    pub body: String,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SandboxLimits {
    pub timeout: Option<Duration>,
    pub loop_iteration_limit: u64,
    pub recursion_limit: usize,
    pub memory_limit: usize,
    pub max_concurrent_calls: usize,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            timeout: Some(Duration::from_secs(600)),
            loop_iteration_limit: 5_000_000,
            recursion_limit: 256,
            memory_limit: DEFAULT_MEMORY_LIMIT,
            max_concurrent_calls: usize::MAX,
        }
    }
}

pub(crate) trait HostBridge: Send + Sync {
    fn call(
        &self,
        op: String,
        payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>>;

    fn notify(&self, _op: &str, _payload: Value) {}

    fn paused(&self) -> Duration {
        Duration::ZERO
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CodeModeRun {
    pub result: Value,
    pub stdout: String,
    pub stderr: String,
}

pub(crate) const WORKER_ARG: &str = "js-sandbox-worker";
#[cfg(test)]
const WORKER_ENV: &str = "NOA_CODE_JS_SANDBOX_WORKER";

type Reply = (u64, Result<Value, String>);

pub(crate) async fn run_workflow_script(
    body: &str,
    meta: &WorkflowMeta,
    args: Option<Value>,
    bridge: Arc<dyn HostBridge>,
    interrupt: Option<Interrupt>,
    limits: SandboxLimits,
) -> Result<Value, String> {
    let start = json!({
        "mode": "workflow",
        "source": format!("(async () => {{\n{body}\n}})()"),
        "meta": { "name": meta.name, "description": meta.description, "phases": meta.phases },
        "args": args,
    });
    run_sandboxed(bridge, interrupt.into_iter().collect(), limits, start)
        .await?
        .outcome
}

pub(crate) async fn run_code_mode(
    code: &str,
    bridge: Arc<dyn HostBridge>,
    interrupts: Vec<Interrupt>,
    limits: SandboxLimits,
) -> Result<CodeModeRun, String> {
    let rewritten = prepare_code_mode_async_body(code)?;
    let start = json!({
        "mode": "code",
        "source": format!("{rewritten}\n__code_mode().then(__resolve_deep);"),
    });
    let finished = run_sandboxed(bridge, interrupts, limits, start).await?;
    Ok(CodeModeRun {
        result: finished.outcome?,
        stdout: finished.stdout,
        stderr: finished.stderr,
    })
}
