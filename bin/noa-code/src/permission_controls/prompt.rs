use noa_code_tools::{PermissionMode, PlanFile};

use super::Controls;
use crate::runtime;

const PLAN_PROMPT: &str = "\n\n<plan_mode>Explore the workspace and propose an implementation plan. Do not change workspace files or run commands with side effects while plan mode is active.";

impl Controls {
    pub(super) fn update_prompt(&self) {
        let verification = self.verification
            && self.rules.permits_tool("verify")
            && self.rules.sandbox_mode(self.base) != PermissionMode::ReadOnly
            && !self.rules.shell_approval_required();
        let mut policy = String::new();
        runtime::configure_verification_prompt(
            &mut policy,
            verification,
            verification && self.verify_tool,
        );
        if self.rules.isolated_worktree() {
            policy.push_str("\n\nThis session runs in an isolated Git worktree. Keep source edits and shell writes inside that worktree.");
        }
        if self.planning() {
            policy.push_str(PLAN_PROMPT);
            if let Some(plan) = self.plan.as_deref().and_then(PlanFile::draft) {
                policy.push_str(&format!(
                    " Use the write or edit tool to maintain the Markdown plan at {}. This is the only file the tools can edit in plan mode. When it is ready, call ExitPlanMode by itself to ask the user to approve the plan.",
                    plan.path().display()
                ));
            }
            policy.push_str("</plan_mode>");
        }
        self.update.write().expect("system prompt update").policy = policy;
    }
}
