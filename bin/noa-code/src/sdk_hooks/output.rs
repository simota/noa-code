use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{
    MESSAGE_DISPLAY, PERMISSION_DENIED, PERMISSION_REQUEST, PRE_TOOL, PROMPT, SESSION_START,
    SKILL_SHELL, STOP, STOP_FAILURE, SUBAGENT_STOP, TEAMMATE_IDLE,
};
use crate::configured_hooks::ConfiguredHook;
use crate::mcp::elicitation;
use crate::model_switch_hooks::PRE_MODEL_SWITCH;

pub(super) fn nonempty_string(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

pub(crate) async fn configured_hook_output(
    cwd: &Path,
    interactive: bool,
    hook: &ConfiguredHook,
    input: Arc<str>,
    event_name: &'static str,
) -> Option<io::Result<Value>> {
    let valid =
        move |output: &Value| event_name == STOP_FAILURE || valid_output(event_name, output);
    let output = Box::pin(hook.command_event(cwd, input.as_bytes(), event_name, valid)).await;
    if output.as_ref().is_ok_and(|value| value["async"] == true) {
        return None;
    }
    if interactive
        && io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && let Ok(value) = &output
        && let Some(sequence) = nonempty_string(&value["terminalSequence"])
        && valid_terminal_hook_sequence(sequence)
    {
        let _ = io::stderr().lock().write_all(sequence.as_bytes());
    }
    Some(output)
}

pub(super) fn event(level: &str, content: String) -> Value {
    json!({"type":"system","subtype":"informational","content":content,"level":level})
}

pub(crate) fn valid_specific_event(event_name: &str, output: &Value) -> bool {
    output["hookEventName"] == event_name
        || event_name == SKILL_SHELL && output["hookEventName"] == PRE_TOOL
}

pub(crate) fn valid_output(event_name: &str, output: &Value) -> bool {
    if event_name == SESSION_START {
        return noa_code_tools::hooks::validate_session_start_output(output).is_ok();
    }
    if matches!(event_name, STOP | SUBAGENT_STOP | TEAMMATE_IDLE)
        && output["decision"] == "block"
        && output["continue"] != false
        && output["reason"]
            .as_str()
            .is_none_or(|reason| reason.trim().is_empty())
    {
        return false;
    }
    output.as_object().is_some_and(|fields| {
        fields.iter().all(|(key, value)| match key.as_str() {
            "async" | "continue" | "suppressOutput" => value.is_boolean(),
            "asyncTimeout" => value.is_number(),
            "stopReason" | "reason" | "systemMessage" => value.is_string(),
            "decision" => matches!(value.as_str(), Some("approve" | "block")),
            "hookSpecificOutput" => {
                valid_specific_event(event_name, value)
                    && value.get("additionalContext").is_none_or(Value::is_string)
                    && (!matches!(event_name, elicitation::EVENT | elicitation::RESULT)
                        || elicitation::valid_specific_output(value))
                    && (event_name != MESSAGE_DISPLAY
                        || value.get("displayContent").is_none_or(Value::is_string))
                    && (event_name != PROMPT
                        || value.get("sessionTitle").is_none_or(Value::is_string)
                            && value
                                .get("suppressOriginalPrompt")
                                .is_none_or(Value::is_boolean))
                    && (!matches!(event_name, PRE_TOOL | SKILL_SHELL)
                        || (value.get("permissionDecision").is_none_or(|decision| {
                            matches!(decision.as_str(), Some("allow" | "ask" | "deny" | "defer"))
                        }) && value
                            .get("permissionDecisionReason")
                            .is_none_or(Value::is_string)
                            && value.get("updatedInput").is_none_or(Value::is_object)))
                    && (event_name != PERMISSION_REQUEST
                        || value.get("decision").is_none_or(|decision| {
                            matches!(decision["behavior"].as_str(), Some("allow" | "deny"))
                                && decision.get("message").is_none_or(Value::is_string)
                                && decision.get("interrupt").is_none_or(Value::is_boolean)
                                && decision.get("updatedInput").is_none_or(Value::is_object)
                        }))
                    && (event_name != PERMISSION_DENIED
                        || value.get("retry").is_none_or(Value::is_boolean))
                    && (event_name != PRE_MODEL_SWITCH
                        || (value.get("permissionDecision").is_none_or(|decision| {
                            matches!(decision.as_str(), Some("allow" | "ask" | "deny"))
                        }) && value
                            .get("permissionDecisionReason")
                            .is_none_or(Value::is_string)))
            }
            _ => true,
        })
    })
}

pub(crate) fn hook_context(label: &str, context: &str) -> String {
    let context = context
        .replace("<system-reminder>", "&lt;system-reminder>")
        .replace("</system-reminder>", "&lt;/system-reminder>");
    format!("<system-reminder>\n{label}:\n{context}\n</system-reminder>")
}

pub(super) fn valid_terminal_hook_sequence(mut sequence: &str) -> bool {
    while !sequence.is_empty() {
        if let Some(rest) = sequence.strip_prefix('\x07') {
            sequence = rest;
            continue;
        }
        let Some((opcode, payload)) = sequence
            .strip_prefix("\x1b]")
            .and_then(|osc| osc.split_once(';'))
        else {
            return false;
        };
        if !matches!(opcode, "0" | "1" | "2" | "9" | "99" | "777") {
            return false;
        }
        let Some(end) = payload.find(char::is_control) else {
            return false;
        };
        let control = &payload[end..];
        let Some(rest) = control
            .strip_prefix('\x07')
            .or_else(|| control.strip_prefix("\x1b\\"))
        else {
            return false;
        };
        sequence = rest;
    }
    true
}
