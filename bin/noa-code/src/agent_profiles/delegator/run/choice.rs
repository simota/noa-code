use noa_code_agent::{DelegatedTask, SessionAgent, SharedTool};
use noa_code_core::{Tool, ToolOutput};
use noa_code_tools::{AgentDefinition, AgentSource, ClaudePermissionMode};

use crate::providers::{Backend, requires_explicit_model};
use crate::tool_selection::Selection;
use crate::tui;

use super::super::super::revival::Revival;
use super::super::super::selection::{add_memory_tools, session_agent};
use super::super::super::skill_runner::WorkflowLink;
use super::super::super::teammate_tools::readonly_tool;
use super::super::{DelegationScope, Delegator, ParentModel};

pub(super) fn subagent_selection(
    task: &DelegatedTask,
    definition: &AgentDefinition,
    disallowed_tools: Vec<String>,
    memory: bool,
    workflow: Option<&WorkflowLink>,
) -> Result<Selection, String> {
    let mut profile = session_agent(&task.agent, definition);
    profile.disallowed_tools.extend(disallowed_tools);
    if memory {
        add_memory_tools(&mut profile);
    }
    let mut selection = Selection::defaults();
    selection.restrict(&profile)?;
    if let Some(requested) = workflow.and_then(|link| link.tools.clone()) {
        selection.restrict(&SessionAgent {
            name: task.agent.clone(),
            tools: Some(requested),
            disallowed_tools: Vec::new(),
        })?;
    }
    Ok(selection)
}

impl Delegator {
    pub(super) fn subagent_plan(
        &self,
        definition: &AgentDefinition,
        teammate: bool,
    ) -> Result<bool, ToolOutput> {
        let rules = &self.settings.permissions;
        match definition
            .permission_mode
            .as_deref()
            .map(str::parse::<ClaudePermissionMode>)
            .transpose()
        {
            _ if teammate || rules.active_mode() == Some(ClaudePermissionMode::Auto) => Ok(false),
            Ok(None) => Ok(false),
            Ok(Some(ClaudePermissionMode::Plan)) => Ok(true),
            Ok(Some(mode)) if Some(mode) == rules.active_mode() => Ok(false),
            Ok(Some(ClaudePermissionMode::Manual)) if rules.active_mode().is_none() => Ok(false),
            _ => Err(ToolOutput::error(
                "This subagent requires a different permission mode. Choose a definition that inherits the session mode or uses plan.",
            )),
        }
    }

    pub(super) fn permitted_tools(
        &self,
        scope: &DelegationScope,
        selection: &Selection,
        teammate: bool,
        plan: bool,
    ) -> Vec<SharedTool> {
        let rules = &self.settings.permissions;
        self.inherited_tools(scope)
            .filter(|tool| {
                let spec = tool.spec();
                (selection.permits(&spec.name)
                    || teammate && crate::task_list::NAMES.contains(&spec.name.as_str()))
                    && (spec.name != crate::code_mode::REPL_TOOL_NAME
                        || selection.requests(crate::code_mode::REPL_TOOL_NAME))
                    && (spec.name != "Monitor" || !selection.denies("bash"))
                    && (teammate || !plan && !rules.planning() || readonly_tool(&spec.name))
            })
            .collect()
    }

    pub(super) fn subagent_model(
        &self,
        task: &DelegatedTask,
        definition: &AgentDefinition,
        scope: &DelegationScope,
        revival: Option<&Revival>,
        inherited_effort: Option<&str>,
    ) -> Result<ParentModel, ToolOutput> {
        let mut main = self.model.read().expect("session model selection").clone();
        if self.backend == Backend::Anthropic {
            main.0 = self
                .settings
                .request_model(self.backend, &main.0, self.settings.permissions.planning())
                .into_owned();
        }
        let parent_model = scope
            .model
            .as_ref()
            .map_or(main.0.as_str(), |parent| &parent.model);
        let requested_model = task.model.as_deref().or(definition.model.as_deref());
        let model = if let Some(revival) = revival {
            revival.model.model.clone()
        } else if self.backend == Backend::Anthropic {
            let (model, blocked) = self.settings.subagent_model(
                requested_model,
                parent_model,
                &main.0,
                definition.source == AgentSource::Builtin && task.agent == "Explore",
            );
            if self.interactive
                && scope.model.is_none()
                && let Some(blocked) = blocked
            {
                eprintln!(
                    "Subagent model {} is unavailable in the active settings. Using {}.",
                    tui::safe_text(&blocked),
                    tui::safe_text(&model),
                );
            }
            model
        } else {
            requested_model
                .filter(|model| *model != "inherit")
                .unwrap_or(parent_model)
                .to_owned()
        };
        if revival.is_none()
            && model != parent_model
            && model != main.0
            && requires_explicit_model(&model)
        {
            return Err(ToolOutput::error(
                "The requested subagent model is unavailable under the current model settings.",
            ));
        }
        let requested_effort = task.effort.as_deref().or(definition.effort.as_deref());
        let explicit_effort = if let Some(revival) = revival {
            revival.model.explicit_effort.as_deref()
        } else {
            requested_effort.or(inherited_effort).or_else(|| {
                scope
                    .model
                    .as_ref()
                    .and_then(|parent| parent.explicit_effort.as_deref())
            })
        };
        let effort = if let Some(revival) = revival {
            revival.model.effort.clone()
        } else if self.backend == Backend::Anthropic {
            self.settings
                .subagent_effort(&model, explicit_effort, (&main.0, &main.1))
        } else {
            explicit_effort
                .or_else(|| scope.model.as_ref().map(|parent| parent.effort.as_str()))
                .unwrap_or(&main.1)
                .to_owned()
        };
        Ok(ParentModel {
            model,
            effort,
            explicit_effort: explicit_effort.map(str::to_owned),
        })
    }
}
