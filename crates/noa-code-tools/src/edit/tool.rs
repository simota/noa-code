use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use crate::notebook::NotebookInput;
use crate::{PermissionMode, PermissionRules, PlanFile};

use super::{Approval, ChangeKind, FileChange, FileChangeFeedback, ProtectedPaths};

impl FileChange {
    pub fn write(mode: PermissionMode, approve: Approval, protected: ProtectedPaths) -> Self {
        Self::new(mode, approve, protected, ChangeKind::Write)
    }

    pub fn edit(mode: PermissionMode, approve: Approval, protected: ProtectedPaths) -> Self {
        Self::new(mode, approve, protected, ChangeKind::Edit)
    }

    pub(crate) fn notebook(
        mode: PermissionMode,
        approve: Approval,
        protected: ProtectedPaths,
    ) -> Self {
        Self::new(mode, approve, protected, ChangeKind::Notebook)
    }

    pub(super) fn new(
        mode: PermissionMode,
        approve: Approval,
        protected: ProtectedPaths,
        kind: ChangeKind,
    ) -> Self {
        Self {
            mode,
            kind,
            approve,
            protected,
            rules: Arc::default(),
            plan: None,
            feedback: None,
        }
    }

    pub fn with_permission_rules(mut self, rules: Arc<PermissionRules>) -> Self {
        self.rules = rules;
        self
    }

    pub fn with_plan(mut self, plan: Option<Arc<PlanFile>>) -> Self {
        self.plan = plan;
        self
    }

    pub(crate) fn with_feedback(mut self, feedback: Option<Arc<dyn FileChangeFeedback>>) -> Self {
        self.feedback = feedback;
        self
    }
}

#[async_trait]
impl Tool for FileChange {
    fn available(&self) -> bool {
        self.rules.permits_tool(self.kind.tool())
            && (self.rules.sandbox_mode(self.mode) != PermissionMode::ReadOnly
                || self.mode != PermissionMode::ReadOnly
                    && self.kind != ChangeKind::Notebook
                    && self.rules.planning()
                    && self.plan.is_some())
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        let (name, description, properties, required) = match self.kind {
            ChangeKind::Notebook => return NotebookInput::spec(),
            ChangeKind::Edit => (
                "edit",
                "Replace text in an existing UTF-8 or BOM-marked UTF-16 LE file. The old text must occur exactly once unless replace_all is true.",
                json!({"path": {"type": "string"}, "old": {"type": "string", "minLength": 1},
                        "new": {"type": "string"}, "replace_all": {"type": "boolean", "default":false}}),
                json!(["path", "old", "new"]),
            ),
            ChangeKind::Write => (
                "write",
                "Create a UTF-8 file or replace an existing UTF-8 or BOM-marked UTF-16 LE file in its original encoding.",
                json!({"path": {"type": "string"}, "content": {"type": "string"}}),
                json!(["path", "content"]),
            ),
        };
        ToolSpec {
            name: name.into(),
            description: description.into(),
            input_schema: json!({
                "type": "object", "properties": properties,
                "required": required, "additionalProperties": false,
            }),
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        self.run_with_file_access(input, cx).await.0
    }

    async fn run_with_file_access(
        &self,
        input: Value,
        cx: &ToolContext,
    ) -> (ToolOutput, Option<PathBuf>) {
        if !self.available() {
            return (
                ToolOutput::rejected("file changes are disabled in read-only mode"),
                None,
            );
        }
        match self.change(input, cx).await {
            Ok((output, path)) => (output, Some(path)),
            Err(error) => (error, None),
        }
    }
}
