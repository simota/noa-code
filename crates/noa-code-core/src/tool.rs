use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{PlanDraftCheckpoint, TOOL_RESULT_MAX_CHARS, ToolOutput, ToolSearchCatalog};

pub fn decode_tool_arguments(arguments: &str) -> Value {
    let arguments = arguments.trim();
    if arguments.is_empty() {
        return json!({});
    }
    serde_json::from_str::<Value>(arguments)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({ "INVALID_JSON": arguments }))
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

pub struct ToolContext {
    pub cwd: PathBuf,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn shared_tool(&self) -> Option<Arc<dyn Tool>> {
        None
    }

    fn spec(&self) -> ToolSpec;
    fn result_char_limit(&self, _output: &ToolOutput) -> usize {
        TOOL_RESULT_MAX_CHARS
    }
    fn tool_search_catalog(&self) -> Option<ToolSearchCatalog<'_>> {
        None
    }
    fn available(&self) -> bool {
        true
    }
    fn requires_serial_execution(&self) -> bool {
        false
    }
    fn interruptible(&self) -> bool {
        false
    }
    fn must_be_called_alone(&self) -> bool {
        false
    }
    fn final_answer(&self, _input: &Value) -> Option<Value> {
        None
    }
    fn on_streaming_call(&self) {}
    async fn context_after_compaction(&self, _cx: &ToolContext) -> Vec<String> {
        Vec::new()
    }
    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput;
    async fn run_with_file_access(
        &self,
        input: Value,
        cx: &ToolContext,
    ) -> (ToolOutput, Option<PathBuf>) {
        (self.run(input, cx).await, None)
    }

    async fn run_serial(
        &self,
        input: Value,
        cx: &ToolContext,
        report_file_access: bool,
        _checkpoint: &mut PlanDraftCheckpoint<'_>,
    ) -> (ToolOutput, Option<PathBuf>) {
        if report_file_access {
            self.run_with_file_access(input, cx).await
        } else {
            (self.run(input, cx).await, None)
        }
    }
}
