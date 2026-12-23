use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{PermissionRules, mcp};
use serde_json::{Value, json};

use super::{DIAGNOSTICS, EXECUTE_CODE, Session};

impl Session {
    fn callable(&self, kind: EditorToolKind) -> Option<mcp::McpTool> {
        let active = self.active.read().expect("IDE connection");
        let connection = active.as_ref()?;
        connection.state.live().then_some(())?;
        let tool = match kind {
            EditorToolKind::Diagnostics => &connection.diagnostics,
            EditorToolKind::Notebook => &connection.notebook,
        };
        tool.as_ref().filter(|tool| tool.available()).cloned()
    }

    pub(crate) fn tools(&self) -> impl Iterator<Item = Box<dyn Tool>> + '_ {
        [EditorToolKind::Diagnostics, EditorToolKind::Notebook]
            .into_iter()
            .map(|kind| Box::new(EditorTool(self.clone(), kind)) as Box<dyn Tool>)
    }

    pub(crate) fn tool_requires_user_interaction(&self, name: &str) -> Option<bool> {
        (name == EXECUTE_CODE).then_some(())?;
        self.callable(EditorToolKind::Notebook)
            .map(|tool| tool.requires_user_interaction())
    }
}

#[derive(Clone, Copy)]
enum EditorToolKind {
    Diagnostics,
    Notebook,
}

struct EditorTool(Session, EditorToolKind);

pub(super) fn notebook_available(rules: &PermissionRules) -> bool {
    rules.permits_external_code_execution() && rules.permits_mcp_tool(EXECUTE_CODE)
}

pub(super) fn valid_notebook_input(input: &Value) -> bool {
    input.as_object().is_some_and(|fields| fields.len() == 1)
        && input["code"]
            .as_str()
            .is_some_and(|code| !code.trim().is_empty())
}

#[async_trait]
impl Tool for EditorTool {
    fn spec(&self) -> ToolSpec {
        match self.1 {
            EditorToolKind::Diagnostics => ToolSpec {
                name: DIAGNOSTICS.into(),
                description: "Get language diagnostics from the connected editor. Pass a file URI or a workspace path to check one file. Omit the URI to list diagnostics for all readable workspace files.".into(),
                input_schema: json!({
                    "type":"object",
                    "properties":{"uri":{"type":"string"}},
                    "additionalProperties":false,
                }),
            },
            EditorToolKind::Notebook => ToolSpec {
                name: EXECUTE_CODE.into(),
                description: "Propose a Python cell for the active Jupyter notebook in the connected editor. The editor asks the user to execute or cancel the cell and returns the result.".into(),
                input_schema: json!({
                    "type":"object",
                    "properties":{"code":{"type":"string","minLength":1}},
                    "required":["code"],
                    "additionalProperties":false,
                }),
            },
        }
    }

    fn available(&self) -> bool {
        self.0.callable(self.1).is_some()
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        if matches!(self.1, EditorToolKind::Notebook) && !valid_notebook_input(&input) {
            return ToolOutput::rejected("IDE notebook execution requires a nonempty code string.");
        }
        match self.0.callable(self.1) {
            Some(tool) => tool.run(input, cx).await,
            None if matches!(self.1, EditorToolKind::Diagnostics) => {
                ToolOutput::error("The IDE is no longer connected.")
            }
            None => ToolOutput::rejected("The requested tool is unavailable in the connected IDE."),
        }
    }
}
