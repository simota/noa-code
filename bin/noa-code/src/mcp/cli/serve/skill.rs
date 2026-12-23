use std::sync::Arc;

use noa_code_core::{Tool, ToolContext, ToolDisposition, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{ContextFiles, SkillShellRuntime, with_skill_shell_runtime};
use serde_json::{Value, json};

use crate::settings::Settings;

pub(super) const NAME: &str = "Skill";

pub(super) struct Skill {
    pub(super) files: ContextFiles,
    pub(super) settings: Arc<Settings>,
    pub(super) shell: SkillShellRuntime,
    pub(super) trusted: bool,
}

#[async_trait]
impl Tool for Skill {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Invoke an installed skill by name, with optional arguments.".into(),
            input_schema: json!({
                "$schema":"https://json-schema.org/draft/2020-12/schema",
                "type":"object",
                "properties":{
                    "skill":{"type":"string","description":"Name of the skill to invoke."},
                    "args":{"type":"string","description":"Optional arguments to the skill."}
                },
                "required":["skill"],"additionalProperties":false,
            }),
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let Some(name) = input["skill"].as_str().map(str::trim) else {
            return ToolOutput::rejected("Skill argument skill must be a string.");
        };
        let name = name.strip_prefix('/').unwrap_or(name);
        if name.is_empty() {
            return ToolOutput::rejected("Tool Skill input is invalid: Invalid skill format.");
        }
        let mut call = json!({"skill":name});
        if let Some(args) = input.get("args") {
            if !args.is_string() {
                return ToolOutput::rejected("Skill argument args must be a string.");
            }
            call["args"] = args.clone();
        }
        let mut output = with_skill_shell_runtime(
            self.shell.clone(),
            self.files.invoke_exported_skill(call, cx, self.trusted),
        )
        .await;
        if let ToolDisposition::Completed(Some(result)) = &mut output.disposition
            && let Some(model) = result["model"].as_str()
        {
            result["model"] = json!(self.settings.main_model_id(model));
        }
        output
    }
}
