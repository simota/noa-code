use std::collections::BTreeMap;
use std::sync::Arc;

use noa_code_core::{ModelError, mcp_tool_server};
use serde_json::{Value, json};

pub(super) type Observer = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
pub(super) struct RefusedSchemas(BTreeMap<String, Vec<Value>>);

impl RefusedSchemas {
    pub(super) fn replace(&self, body: &mut Value) {
        if self.0.is_empty() {
            return;
        }
        for tool in body["tools"].as_array_mut().expect("tools array") {
            if tool["name"]
                .as_str()
                .and_then(|name| self.0.get(name))
                .is_some_and(|schemas| schemas.contains(&tool["input_schema"]))
            {
                tool["input_schema"] = empty_schema();
            }
        }
    }

    pub(super) fn record<'a>(&mut self, body: &'a Value, position: usize) -> Option<&'a str> {
        let tool = body["tools"].as_array()?.get(position)?;
        let name = tool["name"].as_str()?;
        mcp_tool_server(name)?;
        let schema = tool.get("input_schema")?;
        if *schema == empty_schema() {
            return None;
        }
        let original = self.0.entry(name.to_owned()).or_default();
        if original.contains(schema) {
            return None;
        }
        original.push(schema.clone());
        Some(name)
    }
}

fn empty_schema() -> Value {
    json!({"type":"object","properties":{}})
}

pub(super) fn rejected_tool_position(error: &ModelError) -> Option<usize> {
    let ModelError::Http {
        status: 400, body, ..
    } = error
    else {
        return None;
    };
    let response: Value = serde_json::from_str(body).ok()?;
    let error = response.get("error")?;
    if error["type"] != "invalid_request_error" {
        return None;
    }
    if let Some(parameter) = error["param"].as_str() {
        return schema_position(parameter);
    }
    let (path, _) = error["message"].as_str()?.trim_start().split_once(':')?;
    schema_position(path)
}

fn schema_position(path: &str) -> Option<usize> {
    let (position, field) = path
        .strip_prefix("tools.")
        .or_else(|| path.strip_prefix("body.tools."))?
        .split_once('.')?;
    let field = field.strip_prefix("custom.").unwrap_or(field);
    if position.is_empty()
        || !position.bytes().all(|byte| byte.is_ascii_digit())
        || !(field == "input_schema" || field.starts_with("input_schema."))
    {
        return None;
    }
    position.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_a_bad_request_naming_a_tool_schema_field() {
        let response = |status, error: Value| ModelError::Http {
            status,
            body: json!({"error":error}).to_string(),
            retry_after: None,
        };
        for field in [
            "tools.12.custom.input_schema",
            "tools.12.input_schema.properties",
        ] {
            let error = json!({"type":"invalid_request_error","param":null,
                "message":format!("{field}: JSON schema is invalid")});
            assert_eq!(
                rejected_tool_position(&response(400, error.clone())),
                Some(12)
            );
            assert_eq!(rejected_tool_position(&response(403, error)), None);
        }
        let param = json!({"type":"invalid_request_error","message":"Invalid",
            "param":"body.tools.12.input_schema"});
        assert_eq!(rejected_tool_position(&response(400, param)), Some(12));
        for message in [
            "messages.0.content: tools.12.custom.input_schema: JSON schema is invalid",
            "tools.12.custom.description: JSON schema is invalid",
            "tools.12.custom.input_schema_other: JSON schema is invalid",
            "tools.+12.input_schema: JSON schema is invalid",
            "tools.99999999999999999999999999999999.input_schema: JSON schema is invalid",
        ] {
            let error = response(
                400,
                json!({"type":"invalid_request_error","message":message}),
            );
            assert_eq!(rejected_tool_position(&error), None, "{message}");
        }
        let error = response(
            400,
            json!({"type":"authentication_error",
            "message":"tools.12.input_schema: JSON schema is invalid"}),
        );
        assert_eq!(rejected_tool_position(&error), None);
    }

    #[test]
    fn a_refusal_is_bound_to_the_exact_schema_for_the_named_tool() {
        let mut body = json!({"tools":[
            {"name":"read","input_schema":{"type":"object"}},
            {"name":"mcp__fixture__read","input_schema":{"type":"object","required":["query"]}},
            {"name":"mcp__fixture__empty","input_schema":empty_schema()}
        ]});
        let mut refused = RefusedSchemas::default();
        assert!(refused.record(&body, 0).is_none());
        assert!(refused.record(&body, 2).is_none());
        assert!(refused.record(&body, 3).is_none());
        assert_eq!(refused.record(&body, 1), Some("mcp__fixture__read"));
        let mut other = body.clone();
        other["tools"][1]["input_schema"]["required"] = json!(["path"]);
        let expected = other.clone();
        refused.replace(&mut other);
        assert_eq!(other, expected);
        refused.replace(&mut body);
        assert_eq!(body["tools"][1]["input_schema"], empty_schema());
        assert!(refused.record(&body, 1).is_none());
    }
}
