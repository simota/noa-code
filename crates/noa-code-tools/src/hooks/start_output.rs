use std::fmt;

use serde_json::{Map, Value};

#[derive(Debug)]
pub enum HookOutputError {
    Json(serde_json::Error),
    Validation(String),
    UnexpectedEvent(String),
}

impl fmt::Display for HookOutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(
                f,
                "Hook output looks like a JSON object but is not valid JSON — {error}"
            ),
            Self::Validation(error) => write!(f, "Hook JSON output validation failed — {error}"),
            Self::UnexpectedEvent(event) => write!(
                f,
                "Hook returned incorrect event name: expected 'SessionStart' but got '{event}'"
            ),
        }
    }
}

impl std::error::Error for HookOutputError {}

const COMMON_FIELDS: &[(&str, &str)] = &[
    ("continue", "boolean"),
    ("suppressOutput", "boolean"),
    ("stopReason", "string"),
    ("reason", "string"),
    ("systemMessage", "string"),
    ("terminalSequence", "string"),
];
const START_FIELDS: &[(&str, &str)] = &[
    ("additionalContext", "string"),
    ("initialUserMessage", "string"),
    ("sessionTitle", "string"),
    ("reloadSkills", "boolean"),
    ("watchPaths", "array of strings"),
];

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn wrong_type(path: &str, expected: &str, value: &Value) -> HookOutputError {
    HookOutputError::Validation(format!(
        "{path}: expected {expected}, received {}",
        json_type(value)
    ))
}

fn check_fields(
    fields: &Map<String, Value>,
    prefix: &str,
    expected: &[(&str, &str)],
) -> Result<(), HookOutputError> {
    for &(name, kind) in expected {
        let Some(value) = fields.get(name) else {
            continue;
        };
        if kind == "array of strings" {
            let items = value
                .as_array()
                .ok_or_else(|| wrong_type(&format!("{prefix}{name}"), "array", value))?;
            if let Some((index, item)) =
                items.iter().enumerate().find(|(_, item)| !item.is_string())
            {
                return Err(wrong_type(
                    &format!("{prefix}{name}.{index}"),
                    "string",
                    item,
                ));
            }
        } else if json_type(value) != kind {
            return Err(wrong_type(&format!("{prefix}{name}"), kind, value));
        }
    }
    Ok(())
}

pub fn validate_session_start_output(output: &Value) -> Result<(), HookOutputError> {
    let fields = output
        .as_object()
        .ok_or_else(|| wrong_type("output", "object", output))?;
    if output["async"] == true {
        return Ok(());
    }
    check_fields(fields, "", COMMON_FIELDS)?;
    if let Some(decision) = fields.get("decision")
        && !matches!(decision.as_str(), Some("approve" | "block"))
    {
        return Err(wrong_type("decision", "\"approve\" or \"block\"", decision));
    }
    let Some(specific) = fields.get("hookSpecificOutput") else {
        return Ok(());
    };
    let specific = specific
        .as_object()
        .ok_or_else(|| wrong_type("hookSpecificOutput", "object", specific))?;
    let event = specific.get("hookEventName").ok_or_else(|| {
        HookOutputError::Validation(
            "hookSpecificOutput is missing required field \"hookEventName\"".into(),
        )
    })?;
    match event.as_str() {
        Some("SessionStart") => check_fields(specific, "hookSpecificOutput.", START_FIELDS),
        Some(name) if other_hook_output(name, specific) => {
            Err(HookOutputError::UnexpectedEvent(name.to_owned()))
        }
        _ => Err(wrong_type(
            "hookSpecificOutput.hookEventName",
            "\"SessionStart\"",
            event,
        )),
    }
}

fn other_hook_output(event: &str, specific: &Map<String, Value>) -> bool {
    match event {
        "PreToolUse" => specific
            .get("permissionDecision")
            .is_none_or(|value| matches!(value.as_str(), Some("allow" | "ask" | "deny" | "defer"))),
        "PermissionRequest" => specific.get("decision").is_some_and(|decision| {
            matches!(decision["behavior"].as_str(), Some("allow" | "deny"))
        }),
        "PostToolUse"
        | "PostToolUseFailure"
        | "UserPromptSubmit"
        | "UserPromptExpansion"
        | "Setup"
        | "Stop"
        | "SubagentStart"
        | "SubagentStop"
        | "Notification"
        | "FileChanged"
        | "PermissionDenied"
        | "PreModelSwitch"
        | "PostModelSwitch"
        | "Elicitation"
        | "ElicitationResult"
        | "PreSkillShellCommand"
        | "CwdChanged"
        | "PostToolBatch"
        | "MessageDisplay" => true,
        _ => false,
    }
}

pub(super) fn decode(text: &str) -> Result<Option<Value>, HookOutputError> {
    if !(text.starts_with('{') && text.ends_with('}')) {
        return Ok(None);
    }
    match serde_json::from_str(text) {
        Ok(output) => {
            validate_session_start_output(&output)?;
            Ok(Some(output))
        }
        Err(_) if lines_are_plain_logs(text) => Ok(None),
        Err(error) => Err(HookOutputError::Json(error)),
    }
}

fn lines_are_plain_logs(text: &str) -> bool {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .all(|line| {
            let Ok(fields) = serde_json::from_str::<Map<String, Value>>(line) else {
                return false;
            };
            let typed = fields.get("async") == Some(&Value::Bool(true))
                || COMMON_FIELDS
                    .iter()
                    .any(|(key, _)| fields.contains_key(*key))
                || fields.contains_key("decision")
                || fields.contains_key("hookSpecificOutput");
            !typed
                || validate_session_start_output(&Value::Object(fields))
                    .is_err_and(|error| !matches!(error, HookOutputError::UnexpectedEvent(_)))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_start_distinguishes_json_logs_from_multiple_hook_responses() {
        for log in [
            "{\"phase\":\"starting\"}\n{\"phase\":\"done\"}",
            "{\"continue\":\"bad\"}\n{}",
            "{\"systemMessage\":\"unfinished\"",
        ] {
            assert!(decode(log).unwrap().is_none(), "{log}");
        }
        for invalid in [
            "{\"phase\":\"starting\"}\n{\"systemMessage\":\"ready\"}",
            "{\"systemMessage\":}",
            "{\"phase\":\"starting\"}\n{\"not valid\"}",
        ] {
            assert!(
                matches!(decode(invalid), Err(HookOutputError::Json(_))),
                "{invalid}"
            );
        }
    }

    #[test]
    fn session_start_validates_fields_but_keeps_the_async_marker() {
        let async_reply = r#"{"async":true,"systemMessage":9,"asyncTimeout":"invalid"}"#;
        assert_eq!(decode(async_reply).unwrap().unwrap()["async"], true);
        let fields = r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","watchPaths":["relative.txt"],"reloadSkills":true}}"#;
        assert!(decode(fields).unwrap().is_some());
        let missing_event = r#"{"hookSpecificOutput":{"additionalContext":"fixture"}}"#;
        assert!(
            decode(missing_event)
                .unwrap_err()
                .to_string()
                .contains("missing required field")
        );
        let optional_null =
            r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","initialUserMessage":null}}"#;
        assert!(
            decode(optional_null)
                .unwrap_err()
                .to_string()
                .contains("hookSpecificOutput.initialUserMessage")
        );
        let unknown = r#"{"hookSpecificOutput":{"hookEventName":"NotAHookEvent"}}"#;
        assert!(matches!(
            decode(unknown),
            Err(HookOutputError::Validation(_))
        ));
        let wrong_event = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse"}}"#;
        assert!(matches!(
            decode(wrong_event),
            Err(HookOutputError::UnexpectedEvent(_))
        ));
    }
}
