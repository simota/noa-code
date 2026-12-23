use std::io;
use std::sync::Arc;

use noa_code_core::{ApprovedPlan, PlanDraftCheckpoint, PlanUpdate, ToolOutput};
use noa_code_tools::{ClaudePermissionMode, PlanAction, PlanDraft, PlanFile, PlanTool};

use super::Controls;
use crate::tui;

impl Controls {
    pub fn can_review_plan(&self) -> bool {
        self.editable_plan && !self.rules.prompts_disabled()
    }

    pub fn plan_tools(
        &self,
        rich: bool,
        hosted: bool,
    ) -> impl Iterator<Item = Box<dyn noa_code_core::Tool>> {
        [PlanAction::Enter, PlanAction::Exit]
            .into_iter()
            .filter(|action| *action == PlanAction::Enter || self.editable_plan)
            .map(move |action| {
                let controls = self.clone();
                Box::new(PlanTool::new(action, self.rules.clone(), move |action, checkpoint: &mut PlanDraftCheckpoint<'_>| {
                    if action == PlanAction::Enter {
                        controls.set(ClaudePermissionMode::Plan).map_err(str::to_owned)?;
                        Ok(ToolOutput {
                            plan_update: Some(Box::new(PlanUpdate::Mode("plan".into()))),
                            ..ToolOutput::ok("Entered plan mode. Inspect the workspace and prepare a plan before making changes.")
                        })
                    } else if hosted {
                        Err("Plan review requires a response from the permission host.".into())
                    } else {
                        controls.review_plan(rich, checkpoint, tui::review_plan)
                    }
                })) as Box<dyn noa_code_core::Tool>
            })
    }

    pub(super) fn restore_plan(&self, planning: bool, plan_text: Option<&str>) -> io::Result<()> {
        if let Some(plan) = &self.plan {
            if planning && self.editable_plan {
                plan.start(plan_text)?;
            } else if !planning && let Some(approved) = plan_text {
                plan.restore_approved(approved)?;
            } else {
                plan.end();
            }
        }
        Ok(())
    }

    pub fn reset_plan(&self, approved: Option<&str>) -> io::Result<()> {
        if let Some(plan) = &self.plan {
            plan.end();
        }
        let planning = self.planning();
        self.restore_plan(planning, approved.filter(|_| !planning))?;
        self.update_prompt();
        Ok(())
    }

    pub(crate) fn reviewable_plan(&self) -> Result<(Arc<PlanDraft>, String), String> {
        let plan = self
            .plan
            .as_deref()
            .and_then(PlanFile::draft)
            .ok_or("The plan draft is unavailable.")?;
        self.rules
            .permits_plan_review(plan.path())
            .map_err(str::to_owned)?;
        let text = plan
            .read()
            .map_err(|error| format!("Cannot read plan: {error}"))?;
        if text.trim().is_empty() {
            return Err("Write the proposed Markdown plan before calling ExitPlanMode.".into());
        }
        Ok((plan, text))
    }

    pub(crate) fn approve_plan(
        &self,
        text: String,
        mode: ClaudePermissionMode,
        clear_context: bool,
    ) -> Result<ToolOutput, String> {
        let file = self
            .plan
            .as_deref()
            .ok_or("The plan draft is unavailable.")?;
        let name = self.set(mode).map_err(str::to_owned)?;
        file.approve();
        let approved = Box::new(ApprovedPlan {
            text,
            permission_mode: name.to_owned(),
        });
        if clear_context {
            Ok(ToolOutput {
                plan_update: Some(Box::new(PlanUpdate::Reset(approved))),
                ..ToolOutput::ok("The user approved the plan and cleared the planning context.")
            })
        } else {
            let content = format!(
                "The user approved this plan. Continue in {name} mode and implement the approved plan.\n\n{}",
                approved.text,
            );
            Ok(ToolOutput {
                plan_update: Some(Box::new(PlanUpdate::Approved(approved))),
                ..ToolOutput::ok(content)
            })
        }
    }
}
