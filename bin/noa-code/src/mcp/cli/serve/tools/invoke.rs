use noa_code_core::{ToolDisposition, ToolOutput, ToolResultPart, ToolSpec};
use noa_code_tools::with_read_state;
use serde_json::{Map, Value, json};

use crate::mcp::cli::serve::agent;
use crate::mcp::search;
use crate::scheduled_tasks::WAKEUP_TOOL;

use super::runtime::aliases;
use super::{APPROVE, CRON_TOOLS, ENTER_WORKTREE, EXIT_WORKTREE, Workspace, deferred};

impl Workspace {
    pub(in crate::mcp::cli::serve) async fn invoke(
        &self,
        params: Value,
    ) -> Result<Value, (i32, &'static str)> {
        let mut params = match params {
            Value::Object(params) => params,
            _ => return Err((-32602, "Expected an MCP tool call object")),
        };
        let Some(name) = params.remove("name").filter(Value::is_string) else {
            return Err((-32602, "Expected an MCP tool name"));
        };
        let name = match name.as_str().expect("MCP tool name") {
            "Task" => agent::NAME,
            "ListPeers" => agent::LIST,
            name => name,
        };
        let arguments = match params.remove("arguments") {
            None => Map::new(),
            Some(Value::Object(arguments)) => arguments,
            _ => return Err((-32602, "Expected an MCP tool arguments object")),
        };
        let active = self.active();
        let origin = self.origin();
        let runtime = active
            .as_ref()
            .map_or(origin.as_ref(), |active| &active.runtime);
        if name == search::NAME && self.setup.tool_search {
            return Ok(tool_result(
                name,
                search::search_workspace(
                    &Value::Object(arguments),
                    self.specs(runtime).collect(),
                    deferred,
                ),
            ));
        }
        if let Some(tool) = match name {
            ENTER_WORKTREE => Some(ENTER_WORKTREE),
            EXIT_WORKTREE => Some(EXIT_WORKTREE),
            _ => None,
        } {
            if !self.setup.worktree_available(tool) {
                return Err((-32602, "MCP tool is not available"));
            }
            let output = self
                .worktree_call(tool, arguments, &origin, active.as_deref())
                .await;
            return Ok(tool_result(name, output));
        }
        let tool = runtime
            .tools
            .get(name)
            .filter(|tool| tool.available())
            .ok_or((-32602, "MCP tool is not available"))?;
        let scheduled = CRON_TOOLS
            .iter()
            .copied()
            .chain(std::iter::once(WAKEUP_TOOL))
            .find(|operation| *operation == name);
        if let Some(operation) = scheduled
            && let Err(error) =
                runtime
                    .rules
                    .authorize_named_tool(operation, "manage scheduled prompts", APPROVE)
        {
            return Ok(tool_result(name, error));
        }
        if let Some(active) = &active
            && let Err(error) = active.checkout.verify()
        {
            return Ok(tool_result(name, ToolOutput::rejected(error.to_string())));
        }
        let input = if scheduled.is_some() {
            cron_input(tool.spec(), arguments)
        } else {
            native_input(name, arguments)
        };
        let input = match input {
            Ok(input) => input,
            Err(error) => return Ok(tool_result(name, error)),
        };
        let output = with_read_state(
            Some(runtime.read_state.clone()),
            tool.run(Value::Object(input), &runtime.context),
        )
        .await;
        self.record_job(name, &output, &runtime.context.cwd);
        let limit = tool.result_char_limit(&output);
        Ok(tool_result(name, output.bounded(limit)))
    }
}

fn native_input(
    name: &str,
    mut arguments: Map<String, Value>,
) -> Result<Map<String, Value>, ToolOutput> {
    for &(wire, local) in aliases(name) {
        if let Some(value) = arguments.remove(wire)
            && arguments.insert(local.into(), value).is_some()
        {
            return Err(ToolOutput::rejected(format!(
                "Use only one of {wire} and {local}."
            )));
        }
    }
    if name == "Bash"
        && arguments
            .remove("description")
            .is_some_and(|value| !value.is_string())
    {
        return Err(ToolOutput::rejected("Bash description must be a string."));
    }
    if name == "TaskStop"
        && !arguments.contains_key("task_id")
        && let Some(id) = arguments.remove("shell_id")
    {
        arguments.insert("task_id".into(), id);
    }
    Ok(arguments)
}

fn cron_input(
    spec: ToolSpec,
    mut arguments: Map<String, Value>,
) -> Result<Map<String, Value>, ToolOutput> {
    for (key, value) in &mut arguments {
        let kind = spec.input_schema["properties"][key]["type"].as_str();
        if kind == Some("number")
            && let Some(number) = value.as_str().and_then(decimal_number)
        {
            *value = Value::Number(number);
        }
        match kind {
            Some("string") if value.is_string() => {}
            Some("number") if value.is_number() => {}
            Some("boolean") if value.is_boolean() => {}
            Some("boolean")
                if spec.name != WAKEUP_TOOL && matches!(value.as_str(), Some("true" | "false")) =>
            {
                *value = json!(value.as_str() == Some("true"));
            }
            Some(expected) => {
                return Err(ToolOutput::rejected(format!(
                    "{} argument {key} must be a {expected}.",
                    spec.name
                )));
            }
            None => {
                return Err(ToolOutput::rejected(format!(
                    "Unknown {} argument {key}.",
                    spec.name
                )));
            }
        }
    }
    Ok(arguments)
}

fn decimal_number(text: &str) -> Option<serde_json::Number> {
    let text = text.trim();
    let unsigned = text.strip_prefix(['-', '+']).unwrap_or(text);
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let valid = unsigned.split_once('.').map_or_else(
        || digits(unsigned),
        |(whole, fraction)| digits(whole) && digits(fraction),
    );
    valid
        .then(|| {
            text.parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
        })
        .flatten()
}

fn tool_result(name: &str, output: ToolOutput) -> Value {
    let mut content: Vec<Value> = output
        .parts
        .iter()
        .filter_map(|part| match part {
            ToolResultPart::Image(image) => Some(json!({
                "type":"image","data":image.base64(),"mimeType":image.media_type(),
            })),
            ToolResultPart::Text(text) => Some(json!({"type":"text","text":text})),
            ToolResultPart::Pdf(_)
            | ToolResultPart::McpServerError
            | ToolResultPart::Warning(_)
            | ToolResultPart::InvokedSkill(_) => None,
        })
        .collect();
    let mut text = match output.disposition {
        ToolDisposition::Completed(Some(mut result)) if !output.is_error && content.is_empty() => {
            if name == "Bash"
                && let Some(fields) = result.as_object_mut()
            {
                if let Some(path) = fields.remove("outputFile") {
                    fields.insert("backgroundOutputPath".into(), path);
                }
                for (key, default) in [
                    ("stdout", json!("")),
                    ("stderr", json!("")),
                    ("interrupted", json!(false)),
                    ("isImage", json!(false)),
                    ("noOutputExpected", json!(false)),
                ] {
                    fields.entry(key).or_insert(default);
                }
            }
            if name == "Monitor" {
                result["persistent"] = json!(false);
            }
            result.to_string()
        }
        _ => output.content,
    };
    if name == "Bash"
        && output.is_error
        && let Some(failure) = text.strip_prefix("exit: ")
    {
        text = format!("Exit code {failure}");
    }
    if content.is_empty() || !text.is_empty() {
        content.insert(0, json!({"type":"text","text":text}));
    }
    let mut response = json!({"content":content});
    if output.is_error {
        response["isError"] = json!(true);
    }
    response
}
