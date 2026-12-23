use std::sync::Arc;

use noa_code_agent::SharedTool;
use noa_code_core::{Tool, ToolContext, ToolOutput};
use noa_code_tools::PermissionRules;
use serde_json::Value;

use crate::{background_tasks, lsp};

pub(super) fn readonly_tool(name: &str) -> bool {
    matches!(
        name,
        "read" | "glob" | "grep" | "project_context" | "Skill" | lsp::NAME
    )
}

fn teammate_planning_tool(name: &str) -> bool {
    readonly_tool(name) || matches!(name, "SendMessage" | "TaskList" | "TaskGet")
}

pub(super) fn teammate_tool(tool: SharedTool, rules: &Arc<PermissionRules>) -> SharedTool {
    if teammate_planning_tool(&tool.spec().name) {
        tool
    } else {
        let rules = rules.clone();
        tool.available_when(move || !rules.planning())
    }
}

pub(super) struct TeammatePlanTool {
    pub(super) job: background_tasks::Job,
    pub(super) tasks: background_tasks::Tasks,
    pub(super) rules: Arc<PermissionRules>,
    pub(super) can_send: bool,
}

#[noa_code_core::async_trait]
impl Tool for TeammatePlanTool {
    fn spec(&self) -> noa_code_core::ToolSpec {
        noa_code_core::ToolSpec {
            name: "ExitPlanMode".into(),
            description: "Submit your Markdown plan to the team lead. Call this by itself. Wait for approval before making changes.".into(),
            input_schema: serde_json::json!({
                "type":"object","properties":{"plan":{"type":"string","minLength":1}},
                "required":["plan"],"additionalProperties":false
            }),
        }
    }

    fn available(&self) -> bool {
        self.rules.planning() && self.rules.permits_tool("ExitPlanMode")
    }

    fn must_be_called_alone(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        if !self.available() {
            return ToolOutput::error("Plan submission is unavailable in the current mode.");
        }
        let Some(plan) = input["plan"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            return ToolOutput::error("Provide the proposed Markdown plan.");
        };
        if plan.chars().count() > noa_code_core::TOOL_RESULT_MAX_CHARS {
            return ToolOutput::error(
                "The plan is too long for team review. Shorten it and submit it again.",
            );
        }
        self.tasks
            .submit_teammate_plan(&self.job, plan, self.can_send)
    }
}
