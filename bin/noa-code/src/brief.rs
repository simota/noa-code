use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{Approval, PermissionRules};
use serde_json::{Value, json};

pub(crate) const NAME: &str = "SendUserMessage";

pub(crate) fn enabled(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub(crate) struct SendUserMessage {
    pub rules: Arc<PermissionRules>,
    pub approve: Approval,
}

#[async_trait]
impl Tool for SendUserMessage {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Send a Markdown message directly to the user during the turn. Use normal for a reply or progress on their request and proactive for an unsolicited update they need to see. Attachments may reference readable workspace files or a file reference returned by the client's attachment tool.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "message":{"type":"string","minLength":1},
                    "status":{"type":"string","enum":["normal","proactive"]},
                    "attachments":{"type":"array","items":{"oneOf":[
                        {"type":"string"},
                        {"type":"object","properties":{
                            "file_uuid":{"type":"string"},
                            "file_name":{"type":"string"},
                            "size":{"type":"integer","minimum":0},
                            "is_image":{"type":"boolean"}
                        },"required":["file_uuid","file_name","size","is_image"],"additionalProperties":false}
                    ]}}
                },
                "required":["message","status"],
                "additionalProperties":false
            }),
        }
    }

    fn available(&self) -> bool {
        self.rules.permits_tool(NAME)
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let Some((message, status, files)) = message_input(&input) else {
            return ToolOutput::error("Expected a message, status and optional attachments.");
        };
        if message.trim().is_empty() {
            return ToolOutput::error("The user message cannot be empty.");
        }
        if let Err(output) = self.rules.authorize_named_tool(NAME, message, self.approve) {
            return output;
        }
        let mut display = message.to_owned();
        let mut attachments = Vec::with_capacity(files.len());
        for file in files {
            display.push_str("\n  ");
            if let Some(path) = file.as_str() {
                let Ok((_, resolved)) =
                    self.rules
                        .open_workspace_file(&cx.cwd, Path::new(path), &[])
                else {
                    return ToolOutput::error("An attachment is not a readable workspace file.");
                };
                let path = resolved.to_string_lossy();
                display.push_str(&path);
                attachments.push(json!(path));
            } else if let Some(name) = file_reference_name(file) {
                display.push_str(name);
                attachments.push(file.clone());
            } else {
                return ToolOutput::error("Expected an attachment path or file reference.");
            }
        }
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        ToolOutput::ok(display).with_response(json!({
            "message": message,
            "status": status,
            "attachments": attachments,
            "sentAt": timestamp.as_millis(),
            "rendered_locally": true,
        }))
    }
}

fn message_input(input: &Value) -> Option<(&str, &str, &[Value])> {
    let values = input.as_object()?;
    if values
        .keys()
        .any(|key| !matches!(key.as_str(), "message" | "status" | "attachments"))
    {
        return None;
    }
    let message = input["message"].as_str()?;
    let status @ ("normal" | "proactive") = input["status"].as_str()? else {
        return None;
    };
    let files = match values.get("attachments") {
        None => &[],
        Some(attachments) => attachments.as_array()?.as_slice(),
    };
    Some((message, status, files))
}

fn file_reference_name(file: &Value) -> Option<&str> {
    if file.as_object()?.len() != 4 {
        return None;
    }
    file["file_uuid"].as_str()?;
    file["size"].as_u64()?;
    file["is_image"].as_bool()?;
    file["file_name"].as_str()
}
