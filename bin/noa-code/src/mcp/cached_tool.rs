use std::path::PathBuf;
use std::sync::Arc;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use serde_json::Value;

use super::server_entry::ServerEntry;
use super::{Connections, TOOL_CONNECTION_WAIT};

pub(super) struct CachedTool {
    pub(super) spec: ToolSpec,
    pub(super) connections: Connections,
    pub(super) server: String,
    pub(super) entry: Arc<ServerEntry>,
}

pub(super) struct CappedDescriptionTool {
    pub(super) inner: Box<dyn Tool>,
    pub(super) spec: ToolSpec,
}

#[async_trait]
impl Tool for CappedDescriptionTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn result_char_limit(&self, output: &ToolOutput) -> usize {
        self.inner.result_char_limit(output)
    }

    fn available(&self) -> bool {
        self.inner.available()
    }

    fn requires_serial_execution(&self) -> bool {
        self.inner.requires_serial_execution()
    }

    fn interruptible(&self) -> bool {
        self.inner.interruptible()
    }

    fn must_be_called_alone(&self) -> bool {
        self.inner.must_be_called_alone()
    }

    fn final_answer(&self, input: &Value) -> Option<Value> {
        self.inner.final_answer(input)
    }

    async fn context_after_compaction(&self, cx: &ToolContext) -> Vec<String> {
        self.inner.context_after_compaction(cx).await
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        self.inner.run(input, cx).await
    }

    async fn run_with_file_access(
        &self,
        input: Value,
        cx: &ToolContext,
    ) -> (ToolOutput, Option<PathBuf>) {
        self.inner.run_with_file_access(input, cx).await
    }
}

#[async_trait]
impl Tool for CachedTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn available(&self) -> bool {
        self.connections.policy.as_ref().is_some_and(|policy| {
            policy.permits_cached(&self.spec.name)
                && self.connections.get(&self.server).is_some_and(|current| {
                    Arc::ptr_eq(&current.definition, &self.entry.definition)
                        && matches!(current.state, "cached" | "connected")
                })
        })
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        if !self.available() {
            return ToolOutput::rejected("Cached MCP tool is unavailable");
        }
        let Some(entry) = self
            .connections
            .use_cached(&self.server, self.entry.clone(), TOOL_CONNECTION_WAIT)
            .await
        else {
            return ToolOutput::error("MCP discovery did not finish");
        };
        let policy = self
            .connections
            .policy
            .as_ref()
            .expect("MCP connection policy");
        let Some(tool) = entry
            .host_tool(&self.spec.name, policy)
            .filter(|tool| tool.available() && tool.visible_to("model"))
        else {
            return ToolOutput::error(
                entry
                    .detail
                    .clone()
                    .unwrap_or_else(|| "Cached MCP tool is no longer available".into()),
            );
        };
        if !tool.validates_input(&input) {
            return ToolOutput::rejected("Tool arguments do not match the current MCP schema");
        }
        tool.run(input, cx).await
    }
}
