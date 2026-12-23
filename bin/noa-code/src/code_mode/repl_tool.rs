use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::{Interrupt, SharedTool};
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{Approval, ClaudePermissionMode, PermissionClock, PermissionRules};
use serde_json::{Map, Value, json};

use super::REPL_TOOL_NAME;
use super::bridge::ReplBridge;
use crate::js_sandbox::{CODE_MODE_MAX_CONCURRENT_CALLS, SandboxLimits, run_code_mode};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone)]
pub(crate) struct ReplTool {
    tools: Arc<[SharedTool]>,
    rules: Arc<PermissionRules>,
    approve: Approval,
    timeout: Duration,
}

impl ReplTool {
    pub(crate) fn new(
        tools: Arc<[SharedTool]>,
        rules: Arc<PermissionRules>,
        approve: Approval,
    ) -> Self {
        Self {
            tools,
            rules,
            approve,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub(super) fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub(super) fn find_tool(&self, requested: &str) -> Option<SharedTool> {
        if requested.eq_ignore_ascii_case(REPL_TOOL_NAME) {
            return None;
        }
        self.tools
            .iter()
            .find(|tool| {
                let name = tool.spec().name;
                name == requested || name.eq_ignore_ascii_case(requested)
            })
            .cloned()
    }
}

#[async_trait]
impl Tool for ReplTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: REPL_TOOL_NAME.into(),
            description: "Execute JavaScript in the session sandbox to invoke tools (`$`, `bash`, `read`, `edit`, `write`, `grep`, `glob`, `tool`) and return filtered results.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "JavaScript code to execute in Code Mode."
                    }
                },
                "required": ["code"]
            }),
        }
    }

    fn interruptible(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let Some(code) = input.get("code").and_then(Value::as_str) else {
            return ToolOutput::error("REPL requires a `code` string.");
        };
        if let Err(output) = self
            .rules
            .authorize_named_tool(REPL_TOOL_NAME, code, self.approve)
        {
            return output;
        }

        let parent = crate::runtime::active_interrupt();
        let code_interrupt = Interrupt::default();
        let prompts = Arc::new(PermissionClock::default());
        let bridge = Arc::new(ReplBridge::new(
            self.clone(),
            cx.cwd.clone(),
            code_interrupt.clone(),
            parent.clone(),
            prompts.clone(),
            self.rules.active_mode() != Some(ClaudePermissionMode::Auto),
        ));

        let outcome = noa_code_tools::track_permission_wait(
            prompts,
            run_code_mode(
                code,
                bridge.clone(),
                [Some(code_interrupt), parent]
                    .into_iter()
                    .flatten()
                    .collect(),
                SandboxLimits {
                    timeout: Some(self.timeout),
                    max_concurrent_calls: CODE_MODE_MAX_CONCURRENT_CALLS,
                    ..SandboxLimits::default()
                },
            ),
        )
        .await;

        let (tools_used, refused_calls) = bridge.usage();

        let mut response = Map::new();
        response.insert("code".into(), Value::String(code.to_owned()));
        response.insert("toolsUsed".into(), json!(tools_used));
        if !refused_calls.is_empty() {
            response.insert("refusedCalls".into(), Value::Array(refused_calls));
        }

        match outcome {
            Ok(run) => {
                response.insert("result".into(), run.result);
                response.insert("stdout".into(), Value::String(run.stdout));
                response.insert("stderr".into(), Value::String(run.stderr));
                let payload = Value::Object(response);
                ToolOutput::ok(payload.to_string()).with_response(payload)
            }
            Err(error) => {
                response.insert("result".into(), Value::Null);
                response.insert("stdout".into(), Value::String(String::new()));
                response.insert("stderr".into(), Value::String(String::new()));
                response.insert("error".into(), Value::String(error));
                let payload = Value::Object(response);
                ToolOutput::error(payload.to_string()).with_response(payload)
            }
        }
    }
}

pub(crate) fn format_repl_replacement(value: &Value) -> Option<String> {
    let obj = value.as_object()?;
    obj.get("code")?.as_str()?;
    obj.get("stdout")?.as_str()?;
    obj.get("stderr")?.as_str()?;
    if let Some(error) = obj.get("error")
        && !error.is_string()
        && !error.is_null()
    {
        return None;
    }
    let mut sanitized = obj.clone();
    sanitized.remove("uncutOutputNote");
    serde_json::to_string(&Value::Object(sanitized)).ok()
}
