use std::collections::BTreeMap;

use noa_code_core::ToolSpec;
use serde_json::{Value, json};

use super::ToolHeaders;

#[derive(PartialEq)]
pub(super) struct DiscoveredTool {
    pub(super) remote: String,
    pub(super) spec: ToolSpec,
    pub(super) wire_schema: Value,
    pub(super) status: Value,
    pub(super) always_load: Option<bool>,
    pub(super) requires_interaction: bool,
    pub(super) max_result_chars: Option<usize>,
}

impl DiscoveredTool {
    pub(super) fn read_only(&self) -> bool {
        self.status["annotations"]["readOnly"] == true
    }

    pub(super) fn safe_to_repeat(&self) -> bool {
        self.status["annotations"]["idempotent"] == true || self.read_only()
    }

    pub(super) fn headers_changed(&self, next: &Self, arguments: &Value) -> bool {
        if self.remote != next.remote
            || self.spec.name != next.spec.name
            || self.spec.description != next.spec.description
            || self.status != next.status
            || self.always_load != next.always_load
            || self.requires_interaction != next.requires_interaction
            || self.max_result_chars != next.max_result_chars
        {
            return false;
        }
        let previous = &self.wire_schema;
        let next = &next.wire_schema;
        let (Ok(old_headers), Ok(new_headers)) =
            (ToolHeaders::parse(previous), ToolHeaders::parse(next))
        else {
            return false;
        };
        matches!(
            (old_headers.values(arguments), new_headers.values(arguments)),
            (Ok(old), Ok(new)) if old != new
        ) && old_headers.schema_without_annotations(previous)
            == new_headers.schema_without_annotations(next)
    }

    pub(super) fn discovery_record(&self) -> Value {
        let mut status = json!({"name":self.spec.name,"description":self.status["description"].as_str().unwrap_or(&self.remote)});
        if let Some(annotations) = self.status.get("annotations") {
            status["annotations"] = annotations.clone();
        }
        if let Some(visibility) = self.status.pointer("/_meta/ui/visibility") {
            status["_meta"] = json!({"ui":{"visibility":visibility}});
        }
        json!({"status":status,"inputSchema":self.wire_schema,"alwaysLoad":self.always_load})
    }
}

pub(super) struct ToolInventory<T> {
    pub(super) entries: Vec<T>,
    pub(super) omissions: BTreeMap<String, ToolOmission>,
}

#[derive(PartialEq, Eq)]
pub(super) struct ToolOmission {
    pub(super) reason: &'static str,
    pub(super) model_visible: bool,
}

impl<T> ToolInventory<T> {
    pub(super) fn map_entries<U>(self, convert: impl FnMut(T) -> U) -> ToolInventory<U> {
        ToolInventory {
            entries: self.entries.into_iter().map(convert).collect(),
            omissions: self.omissions,
        }
    }
}

pub(super) fn tool_status(name: &str, tool: &Value) -> Value {
    let mut status = json!({"name":name});
    if let Some(description) = tool.get("description").filter(|value| value.is_string()) {
        status["description"] = description.clone();
    }
    let annotations: serde_json::Map<_, _> = [
        ("readOnlyHint", "readOnly"),
        ("idempotentHint", "idempotent"),
        ("destructiveHint", "destructive"),
        ("openWorldHint", "openWorld"),
    ]
    .into_iter()
    .filter_map(|(hint, key)| {
        tool["annotations"][hint]
            .as_bool()
            .map(|flag| (key.into(), json!(flag)))
    })
    .collect();
    if !annotations.is_empty() {
        status["annotations"] = Value::Object(annotations);
    }
    let meta = &tool["_meta"];
    let mut ui_meta = serde_json::Map::new();
    let is_ui_uri = |uri: &Value| uri.as_str().is_some_and(|uri| uri.starts_with("ui://"));
    if let Some(ui) = meta.get("ui").filter(|ui| ui.is_object()) {
        let is_visibility = |value: &Value| matches!(value.as_str(), Some("model" | "app"));
        let visibility = ui["visibility"].as_array();
        if ui.get("resourceUri").is_none_or(is_ui_uri)
            && ui
                .get("visibility")
                .is_none_or(|_| visibility.is_some_and(|items| items.iter().all(is_visibility)))
            && ui.to_string().encode_utf16().count() <= 4096
        {
            ui_meta.insert("ui".into(), ui.clone());
        } else if let Some(items) = visibility {
            let valid = items
                .iter()
                .filter(|entry| is_visibility(entry))
                .collect::<Vec<_>>();
            if !valid.is_empty() {
                ui_meta.insert("ui".into(), json!({"visibility":valid}));
            }
        }
    }
    if let Some(uri) = meta.get("ui/resourceUri").filter(|uri| {
        is_ui_uri(uri)
            && uri
                .as_str()
                .is_some_and(|uri| uri.encode_utf16().count() <= 4096)
    }) {
        ui_meta.insert("ui/resourceUri".into(), uri.clone());
    }
    if !ui_meta.is_empty() {
        status["_meta"] = Value::Object(ui_meta);
    }
    status
}

pub(super) fn tool_visible_to(status: &Value, audience: &str) -> bool {
    (audience != "model"
        || status["name"]
            .as_str()
            .is_some_and(noa_code_core::mcp_tool_name_fits_model))
        && status["_meta"]["ui"]["visibility"]
            .as_array()
            .is_none_or(|items| items.iter().any(|item| item == audience))
}

pub(super) fn model_name_warning(name: &str) -> Option<String> {
    (!noa_code_core::mcp_tool_name_fits_model(name))
        .then(|| format!("MCP tool {name:?} exceeds the model's 128-character tool name limit"))
}
