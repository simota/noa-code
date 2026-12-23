use std::io;
use std::path::Path;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::parse;

use super::skill_tool::SkillCallMode;
use super::{ContextFiles, contained_file, read_context};

impl ContextFiles {
    fn load(&self, cwd: &Path, name: &str) -> std::io::Result<String> {
        let path = self
            .files
            .get(name)
            .filter(|path| self.rules.permits_context_file(path))
            .and_then(|path| contained_file(cwd, path))
            .filter(|path| self.rules.permits_context_file(path))
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "unknown or inaccessible project context",
                )
            })?;
        read_context(&path)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ContextInput {
    pub(super) name: String,
    pub(super) arguments: Option<String>,
}

#[async_trait]
impl Tool for ContextFiles {
    fn available(&self) -> bool {
        self.rules.permits_tool("project_context")
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "project_context".into(),
            description: self.summary(),
            input_schema: json!({
                "type":"object","properties":{
                    "name":{"type":"string"},
                    "arguments":{"type":"string","description":"Optional arguments to expand when loading a skill"}
                },
                "required":["name"],"additionalProperties":false,
            }),
        }
    }

    fn requires_serial_execution(&self) -> bool {
        self.fork_handler.is_some()
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        if !self.available() {
            return ToolOutput::rejected("denied by Claude Code settings");
        }
        let args: ContextInput = match parse(input.clone()) {
            Ok(input) => input,
            Err(error) => return error,
        };
        let loaded = if args.name.starts_with("skill:") {
            return self
                .run_skill(input, cx, SkillCallMode::Legacy)
                .await
                .unwrap_or_else(|error| error);
        } else if args.arguments.is_some() {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "arguments require a skill name",
            ))
        } else {
            self.load(&cx.cwd, &args.name)
        };
        match loaded {
            Ok(text) => ToolOutput::ok(text),
            Err(error) => ToolOutput::error(format!("cannot load project context: {error}")),
        }
    }
}
