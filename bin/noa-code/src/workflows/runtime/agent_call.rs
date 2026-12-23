use std::future::Future;
use std::pin::Pin;

use noa_code_agent::Interrupt;
use noa_code_core::ToolOutput;
use serde_json::{Value, json};

use crate::workflows::StaggerRole;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AgentToolCall {
    pub name: String,
    pub state: String,
    pub input_preview: String,
    pub result_preview: String,
}

#[derive(Clone, Debug)]
pub(crate) struct AgentCallSpec {
    pub prompt: String,
    pub label: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub agent_type: Option<String>,
    pub tools: Option<Vec<String>>,
    pub schema: Option<Value>,
    pub stall_ms: Option<u64>,
    pub cwd: Option<String>,
}

impl AgentCallSpec {
    pub(crate) fn fingerprint(&self) -> String {
        json!({
            "prompt": self.prompt,
            "model": self.model,
            "effort": self.effort,
            "agentType": self.agent_type,
            "tools": self.tools,
            "schema": self.schema,
            "cwd": self.cwd,
        })
        .to_string()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct AgentCallOutcome {
    pub value: Value,
    pub tokens: u64,
    pub tool_calls: Vec<AgentToolCall>,
}

#[derive(Clone, Debug)]
pub(crate) enum AgentCallError {
    Stalled,
    StreamIdle,
    Stopped,
    ApiError(String),
    Failed(String),
}

pub(crate) type WorkflowDrive = Pin<Box<dyn Future<Output = ToolOutput> + Send>>;
pub(crate) type ContextBinder = Box<dyn FnOnce(WorkflowDrive) -> WorkflowDrive + Send>;

pub(crate) trait WorkflowAgentExecutor: Send + Sync {
    fn bind_context(&self) -> ContextBinder {
        Box::new(|drive| drive)
    }

    fn run_agent(
        &self,
        spec: AgentCallSpec,
        interrupt: Interrupt,
        stagger_role: StaggerRole,
    ) -> Pin<Box<dyn Future<Output = Result<AgentCallOutcome, AgentCallError>> + Send + '_>>;
}

pub(super) fn parse_agent_spec(payload: &Value) -> Result<AgentCallSpec, String> {
    let prompt = payload
        .get("prompt")
        .and_then(Value::as_str)
        .ok_or_else(|| "agent() requires a prompt string.".to_owned())?
        .to_owned();
    let opts = payload.get("options").and_then(Value::as_object);
    let string_opt = |key: &str| {
        opts.and_then(|map| map.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let tools = opts
        .and_then(|map| map.get("tools"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });
    let schema = opts
        .and_then(|map| map.get("schema"))
        .filter(|value| !value.is_null())
        .cloned();
    let stall_ms = opts
        .and_then(|map| map.get("stallMs"))
        .and_then(Value::as_u64);
    Ok(AgentCallSpec {
        prompt,
        label: string_opt("label"),
        model: string_opt("model"),
        effort: string_opt("effort"),
        agent_type: string_opt("agentType").or_else(|| string_opt("subagent_type")),
        tools,
        schema,
        stall_ms,
        cwd: string_opt("cwd"),
    })
}
