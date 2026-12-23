use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolDisposition, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Approval, ApprovalRequest, SkillPermissions, parse};

use super::context_tool::ContextInput;
use super::skills;
use super::{ContextFiles, ForkedSkill, SkillContent};

impl ContextFiles {
    pub fn with_skill_approval(mut self, approve: Approval) -> Self {
        self.approve = approve;
        self
    }

    pub fn set_skill_observer(
        &mut self,
        observer: impl Fn(String) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync + 'static,
    ) {
        self.skill_observer = Some(Arc::new(observer));
    }

    pub fn skill_tool(&self) -> Box<dyn Tool> {
        Box::new(SkillTool(self.clone(), None))
    }

    pub fn skill_tool_with_mcp(&self, mcp: Arc<dyn crate::mcp::SkillSource>) -> Box<dyn Tool> {
        Box::new(SkillTool(self.clone(), Some(mcp)))
    }

    pub async fn invoke_exported_skill(
        &self,
        input: Value,
        cx: &ToolContext,
        trusted: bool,
    ) -> ToolOutput {
        if !self.rules.permits_tool("Skill") {
            return ToolOutput::rejected("denied by Claude Code settings");
        }
        self.run_skill(input, cx, SkillCallMode::Exported { trusted })
            .await
            .unwrap_or_else(|error| error)
    }

    pub fn with_fork_handler(
        mut self,
        handler: impl Fn(ForkedSkill, PathBuf) -> Pin<Box<dyn Future<Output = ToolOutput> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.fork_handler = Some(Arc::new(handler));
        self
    }

    pub(super) async fn run_skill(
        &self,
        input: Value,
        cx: &ToolContext,
        mode: SkillCallMode,
    ) -> Result<ToolOutput, ToolOutput> {
        let legacy = matches!(mode, SkillCallMode::Legacy);
        let exported = match mode {
            SkillCallMode::Exported { trusted } => Some(trusted),
            _ => None,
        };
        let mut call = SkillInput::parse(input.clone(), legacy)?;
        let (mut skill, access) =
            self.model_skill(&call.skill, call.args.as_deref(), exported.is_some())?;
        let target = call.args.as_ref().map_or_else(
            || call.skill.clone(),
            |args| format!("{} {args}", call.skill),
        );
        if let Some(updated) = access
            .check_input(
                self.approve,
                ApprovalRequest::Tool {
                    name: "Skill",
                    target: &target,
                },
                &input,
            )
            .await?
        {
            call = SkillInput::parse(updated.input, legacy)?;
            (skill, _) = self.model_skill(&call.skill, call.args.as_deref(), exported.is_some())?;
        }
        let arguments = call.args.as_deref().or((!legacy).then_some(""));
        let source = self.skill_source(&skill);
        let mut prepared = skill
            .prepare((&call.skill, source), arguments, true, &self.project_root)
            .map_err(|error| ToolOutput::error(format!("Cannot load skill: {error}")))?;
        self.check_exported(exported, &prepared)?;
        self.note_ignored_skill_tools(prepared.permissions());
        prepared
            .expand_effort()
            .await
            .map_err(|error| ToolOutput::error(format!("Cannot load skill: {error}")))?;
        let runtime = skills::active_shell_runtime();
        let prepared = match prepared {
            SkillContent::Shell(script) => script
                .render(
                    runtime.bash.as_ref(),
                    runtime.disabled,
                    cx,
                    runtime.guard.as_deref(),
                    (source, "claude"),
                )
                .await
                .map_err(|error| ToolOutput::error(format!("Cannot load skill: {error}")))?,
            other => other,
        };
        match prepared {
            SkillContent::Inline {
                body,
                permissions,
                effort,
                model,
            } => {
                if let Some(trusted) = exported {
                    return Ok(self.exported_inline(&call.skill, trusted, &permissions, model));
                }
                if !legacy && let Some(effort) = effort {
                    runtime.apply_effort(effort).await.map_err(|error| {
                        ToolOutput::error(format!("Cannot apply skill effort: {error}"))
                    })?;
                }
                if let Some(observer) = &self.skill_observer {
                    observer(call.skill.clone()).await;
                }
                if let Some(hooks) = permissions.hooks()
                    && let Some(register) = runtime.register_hooks
                {
                    register(hooks);
                }
                permissions.activate();
                let output = ToolOutput::ok(body).with_invoked_skill(&call.skill);
                Ok(if legacy {
                    output
                } else {
                    output.with_response(
                        json!({"success":true,"commandName":call.skill,"status":"inline"}),
                    )
                })
            }
            SkillContent::Fork(skill) => match &self.fork_handler {
                Some(handler) => {
                    if let Some(observer) = &self.skill_observer {
                        observer(call.skill.clone()).await;
                    }
                    let output = handler(skill, cx.cwd.clone()).await;
                    Ok(if !legacy && !output.is_error {
                        forked_response(&call.skill, exported.is_some(), output)
                    } else {
                        output
                    })
                }
                None => Err(ToolOutput::error(
                    "Forked skills require an available subagent.",
                )),
            },
            SkillContent::Shell(_) => unreachable!("unwrapped skill template"),
        }
    }

    fn check_exported(
        &self,
        exported: Option<bool>,
        prepared: &SkillContent,
    ) -> Result<(), ToolOutput> {
        if exported == Some(false) && matches!(prepared, SkillContent::Shell(_)) {
            return Err(ToolOutput::rejected(
                "Skill not run: it has inline shell commands, and the folder this server started in isn't trusted.",
            ));
        }
        if exported.is_some()
            && self.fork_handler.is_none()
            && (matches!(prepared, SkillContent::Fork(_))
                || matches!(prepared, SkillContent::Shell(shell) if shell.is_fork()))
        {
            return Err(ToolOutput::error(
                "Forked skills require an available subagent.",
            ));
        }
        Ok(())
    }

    fn exported_inline(
        &self,
        name: &str,
        trusted: bool,
        permissions: &SkillPermissions,
        model: Option<String>,
    ) -> ToolOutput {
        let mut result = json!({"success":true,"commandName":name});
        if trusted {
            let grants = self.rules.skill_tool_grants(permissions);
            if !grants.is_empty() {
                result["allowedTools"] = json!(grants);
            }
        }
        if let Some(model) = model.filter(|model| model != "inherit") {
            result["model"] = json!(model);
        }
        ToolOutput::ok("").with_response(result)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillInput {
    skill: String,
    args: Option<String>,
}

pub(super) enum SkillCallMode {
    Legacy,
    Model,
    Exported { trusted: bool },
}

impl SkillInput {
    fn parse(input: Value, legacy: bool) -> Result<Self, ToolOutput> {
        if legacy {
            let input: ContextInput = parse(input)?;
            let name = input
                .name
                .strip_prefix("skill:")
                .ok_or_else(|| ToolOutput::rejected("Expected a skill name."))?;
            Ok(Self {
                skill: name.to_owned(),
                args: input.arguments,
            })
        } else {
            parse(input)
        }
    }
}

struct SkillTool(ContextFiles, Option<Arc<dyn crate::mcp::SkillSource>>);

impl SkillTool {
    fn mcp_choices(&self) -> Vec<(String, String)> {
        let Some(mcp) = &self.1 else {
            return Vec::new();
        };
        let mut choices = mcp.choices();
        let catalog = self.0.catalog.read().expect("skill catalog");
        choices.retain(|(name, _)| !catalog.entries.contains_key(name));
        choices
    }
}

#[async_trait]
impl Tool for SkillTool {
    fn spec(&self) -> ToolSpec {
        let mut description =
            String::from("Invoke an available skill by name with optional arguments.");
        self.0.list_model_skills(&mut description, "");
        if self.1.as_ref().is_some_and(|mcp| mcp.supports_uri_lookup()) {
            description.push_str(
                "\nFor an explicit MCP skill URI, use `<server>:<URI>` as the skill name.",
            );
        }
        for (name, detail) in self.mcp_choices() {
            description.push_str(&format!("\n- {name} (MCP) — "));
            description.extend(detail.chars().filter(|ch| !ch.is_control()));
        }
        ToolSpec {
            name: "Skill".into(),
            description,
            input_schema: json!({
                "type":"object",
                "properties":{"skill":{"type":"string"}, "args":{"type":"string"}},
                "required":["skill"], "additionalProperties":false
            }),
        }
    }

    fn available(&self) -> bool {
        if !self.0.rules.permits_tool("Skill") {
            return false;
        }
        let local = self
            .0
            .catalog
            .read()
            .expect("skill catalog")
            .entries
            .values()
            .any(|skill| skill.model_invocable);
        local
            || !self.mcp_choices().is_empty()
            || self.1.as_ref().is_some_and(|mcp| mcp.supports_uri_lookup())
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        if !self.0.rules.permits_tool("Skill") {
            return ToolOutput::rejected("denied by Claude Code settings");
        }
        if let Some(mcp) = &self.1 {
            let call = match SkillInput::parse(input.clone(), false) {
                Ok(call) => call,
                Err(error) => return error,
            };
            let local = self
                .0
                .catalog
                .read()
                .expect("skill catalog")
                .entries
                .contains_key(&call.skill);
            if !local
                && let Some(output) = mcp
                    .invoke(
                        &call.skill,
                        call.args.as_deref().unwrap_or_default(),
                        &input,
                    )
                    .await
            {
                return output;
            }
        }
        self.0
            .run_skill(input, cx, SkillCallMode::Model)
            .await
            .unwrap_or_else(|error| error)
    }
}

fn forked_response(name: &str, exported: bool, output: ToolOutput) -> ToolOutput {
    let mut result =
        json!({"success":true,"commandName":name,"status":"forked","result":output.content});
    if exported
        && let ToolDisposition::Completed(Some(details)) = &output.disposition
        && let Some(id) = details.get("agentId")
    {
        result["agentId"] = id.clone();
    }
    output.with_response(result)
}
