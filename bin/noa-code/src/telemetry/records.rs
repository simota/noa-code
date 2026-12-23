use std::time::Duration;

use serde_json::Value;

pub(crate) struct ToolDecisionRecord<'a> {
    pub(crate) tool_use_id: &'a str,
    pub(crate) tool_name: &'a str,
    pub(crate) input: &'a Value,
    pub(crate) decision: &'a str,
    pub(crate) source: &'a str,
    pub(crate) permission_mode: &'a str,
    pub(crate) file_path: Option<&'a str>,
}

pub(crate) struct ToolTelemetryRecord<'a> {
    pub(crate) tool_use_id: &'a str,
    pub(crate) tool_name: &'a str,
    pub(crate) input: &'a Value,
    pub(crate) output_content: &'a str,
    pub(crate) is_error: bool,
    pub(crate) duration: Duration,
    pub(crate) wait_duration: Duration,
    pub(crate) decision: &'a str,
    pub(crate) decision_source: &'a str,
    pub(crate) file_path: Option<&'a str>,
    pub(crate) diff_text: Option<&'a str>,
    pub(crate) is_file_text_read: bool,
    pub(crate) mcp_server_scope: Option<&'a str>,
}

pub(crate) struct HookSpanRecord<'a> {
    pub(crate) hook_event: &'a str,
    pub(crate) hook_name: &'a str,
    pub(crate) num_hooks: usize,
    pub(crate) hook_definitions: Option<&'a str>,
    pub(crate) duration: Duration,
    pub(crate) num_success: usize,
    pub(crate) num_blocking: usize,
    pub(crate) num_non_blocking_error: usize,
    pub(crate) num_cancelled: usize,
    pub(crate) failed: bool,
}
