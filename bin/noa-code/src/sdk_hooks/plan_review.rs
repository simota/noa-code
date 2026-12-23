use std::sync::Arc;

use noa_code_agent::{Interrupt, ToolInvocation, ToolPreparation};
use noa_code_core::ToolOutput;
use noa_code_tools::ClaudePermissionMode;
use serde_json::{Value, json};

use super::permission::AskOptions;
use super::tool_hooks::ToolHooks;

impl ToolHooks {
    pub(super) fn hosts_plan_review(&self, name: &str) -> bool {
        name == "ExitPlanMode"
            && self.session.print
            && (self.session.permission_host || self.session.mcp_permission_prompt.is_some())
    }

    pub(super) async fn review_hosted_plan(
        &self,
        call: ToolInvocation<'_>,
        preparation: &ToolPreparation,
        interrupt: Option<&Interrupt>,
    ) -> Result<ToolOutput, String> {
        let permissions = &self.session.permissions;
        let (draft, text) = permissions.reviewable_plan()?;
        let mut input = preparation
            .input
            .as_ref()
            .unwrap_or(call.input)
            .as_object()
            .cloned()
            .ok_or("expected an object")?;
        input.insert("plan".into(), json!(text));
        let approval = self
            .ask(
                &call.spec.name,
                call.id,
                &Value::Object(input),
                AskOptions {
                    plan_review: true,
                    ..AskOptions::default()
                },
                interrupt,
            )
            .await?;
        if interrupt.is_some_and(Interrupt::requested) {
            return Err("Plan review was interrupted before approval.".into());
        }
        if !permissions.planning()
            || !self.session.rules.permits_tool(&call.spec.name)
            || self.session.rules.prompts_disabled()
        {
            return Err("Plan review is unavailable under the active permissions.".into());
        }
        let (current, current_text) = permissions.reviewable_plan()?;
        if !Arc::ptr_eq(&draft, &current)
            || text != current_text
            || approval
                .replacement
                .as_ref()
                .and_then(|input| input.get("plan"))
                .is_some_and(|plan| plan.as_str() != Some(text.as_str()))
        {
            return Err(
                "The plan changed during review. Request approval for the current draft.".into(),
            );
        }
        self.apply_approved_permission_updates(&approval.updates);
        let mode = permissions
            .active_mode()
            .filter(|mode| *mode != ClaudePermissionMode::Plan)
            .unwrap_or(ClaudePermissionMode::Manual);
        permissions.approve_plan(text, mode, false)
    }
}
