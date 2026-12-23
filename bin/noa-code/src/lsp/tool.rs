use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_core::{TOOL_RESULT_MAX_CHARS, Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::PermissionRules;
use noa_code_tools::lsp::ToolInput as Input;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::{NAME, Server, Servers, State, wire};

const OPERATIONS: [&str; 9] = [
    "goToDefinition",
    "findReferences",
    "hover",
    "documentSymbol",
    "workspaceSymbol",
    "goToImplementation",
    "prepareCallHierarchy",
    "incomingCalls",
    "outgoingCalls",
];

#[derive(Clone)]
pub(crate) struct LanguageTool {
    pub(super) servers: Servers,
    pub(super) rules: Arc<PermissionRules>,
    pub(super) launch_roots: Arc<[(PathBuf, PathBuf)]>,
    pub(super) worktree: Option<PathBuf>,
}

#[async_trait]
impl Tool for LanguageTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Query a configured language server for definitions, references, type information, symbols, implementations, and call hierarchies. File positions use 1-based lines and UTF-16 columns.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "operation":{"type":"string","enum":OPERATIONS},
                    "filePath":{"type":"string","minLength":1},
                    "line":{"type":"integer","minimum":1},
                    "character":{"type":"integer","minimum":1},
                    "query":{"type":"string","description":"Symbol name for workspaceSymbol."}
                },
                "required":["operation","filePath"],
                "additionalProperties":false
            }),
        }
    }

    fn available(&self) -> bool {
        self.servers.available() && self.rules.permits_tool(NAME) && self.rules.permits_tool("read")
    }

    fn interruptible(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let Ok(input) = serde_json::from_value::<Input>(input) else {
            return ToolOutput::rejected("LSP requires an operation and filePath.");
        };
        if !OPERATIONS.contains(&input.operation.as_str()) || input.file_path.as_os_str().is_empty()
        {
            return ToolOutput::rejected("Invalid LSP operation or file path.");
        }
        if !matches!(
            input.operation.as_str(),
            "documentSymbol" | "workspaceSymbol"
        ) && input.position().is_none()
        {
            return ToolOutput::rejected(
                "This LSP operation requires a positive line and character.",
            );
        }
        if !self.rules.permits_tool(NAME) || !self.rules.permits_tool("read") {
            return ToolOutput::rejected("LSP or file reads are denied by Claude Code settings.");
        }
        match self.query(&input, cx).await {
            Ok(value) => ToolOutput::ok(value.to_string()).bounded(TOOL_RESULT_MAX_CHARS),
            Err(error) => ToolOutput::error(format!("LSP failed: {error}")),
        }
    }
}

impl LanguageTool {
    pub(crate) fn new(
        servers: Servers,
        rules: Arc<PermissionRules>,
        launch_roots: Arc<[(PathBuf, PathBuf)]>,
    ) -> Self {
        Self {
            servers,
            rules,
            launch_roots,
            worktree: None,
        }
    }

    pub(crate) fn for_worktree(servers: Servers, rules: Arc<PermissionRules>, root: &Path) -> Self {
        Self {
            worktree: Some(root.to_owned()),
            ..Self::new(servers, rules, Arc::default())
        }
    }

    pub(super) fn connection(&self, server: &Arc<Server>) -> Result<Arc<Mutex<State>>, String> {
        match &self.worktree {
            Some(root) => self
                .servers
                .worktree_connection(root, server)
                .ok_or_else(|| "the language server worktree is no longer active".into()),
            None => Ok(server.state.clone()),
        }
    }

    async fn query(&self, input: &Input, cx: &ToolContext) -> Result<Value, String> {
        let (server, document) = self.source(&input.file_path, cx, false)?;
        let uri = document.uri.as_str();
        let mut result = self
            .connection(&server)?
            .lock()
            .await
            .with_connection(&document, async |connection| {
                connection
                    .sync_document(uri, &document.language, &document.text)
                    .await?;
                execute(input, connection, uri).await
            })
            .await?;
        if let Some(values) = result.as_array_mut() {
            values.retain(|value| self.permits_locations(value));
        } else if !self.permits_locations(&result) {
            return Ok(Value::Null);
        }
        Ok(result)
    }
}

async fn execute(
    input: &Input,
    connection: &mut wire::Connection,
    uri: &str,
) -> Result<Value, wire::Error> {
    let params = if input.operation == "workspaceSymbol" {
        json!({"query":input.query.as_deref().unwrap_or("")})
    } else {
        let mut params = json!({"textDocument":{"uri":uri}});
        if let Some(position) = input.position() {
            params["position"] = position;
        }
        if input.operation == "findReferences" {
            params["context"] = json!({"includeDeclaration": true});
        }
        params
    };
    let result = connection.request(input.method(), params).await?;
    let direction = match input.operation.as_str() {
        "incomingCalls" => "callHierarchy/incomingCalls",
        "outgoingCalls" => "callHierarchy/outgoingCalls",
        _ => return Ok(result),
    };
    let mut calls = Vec::new();
    for item in result.as_array().into_iter().flatten() {
        let result = connection.request(direction, json!({"item": item})).await?;
        if let Value::Array(entries) = result {
            calls.extend(entries);
        }
    }
    Ok(json!(calls))
}
