use noa_code_core::{Block, ToolOutput};
use serde_json::json;

use super::mail::escape_context;
use super::team_inbox::persist;
use super::teammates::{TeamMode, TeammatePlanRequest, TeammatePrompt};
use super::{Job, MailState, Notification, NotificationKind, Tasks};
use crate::managed_sessions;

impl Tasks {
    pub(crate) fn submit_teammate_plan(&self, job: &Job, text: &str, can_send: bool) -> ToolOutput {
        let mut data = self.0.data.lock().expect("background tasks");
        let mailbox = job.mailbox.state.lock().expect("subagent mailbox");
        if !matches!(*mailbox, MailState::Accepting { .. }) || job.interrupt.requested() {
            return ToolOutput::error("This teammate is stopping.");
        }
        let mut plan = job
            .teammate
            .as_ref()
            .expect("teammate")
            .plan
            .lock()
            .expect("teammate plan");
        let automatic = plan.mode == TeamMode::AutoApprovePlan;
        if !automatic {
            if plan.mode != TeamMode::ReviewPlan
                || plan.next_mode.is_some_and(|mode| !mode.planning())
            {
                return ToolOutput::error(
                    "The teammate is no longer submitting a plan for review.",
                );
            }
            if !can_send {
                return ToolOutput::error(
                    "Teammate plan review requires the SendMessage tool in the lead session.",
                );
            }
            if plan.request.is_some() || plan.approval_queued {
                return ToolOutput::ok(
                    "The team lead is already reviewing a plan from this teammate. Wait for the decision.",
                );
            }
        }
        let id = match managed_sessions::random_session_id() {
            Ok(id) => id,
            Err(error) => {
                return ToolOutput::error(format!("Cannot create plan review request: {error}"));
            }
        };
        let body = json!({"type":"plan_approval_request","request_id":id,"plan":text});
        let receipt = match persist(
            self.lead_inbox().as_ref(),
            job.teammate_name(),
            &body.to_string(),
            Some("plan approval request"),
        ) {
            Ok(receipt) => receipt,
            Err(error) => {
                return ToolOutput::error(format!("Plan not submitted. {}", error.content));
            }
        };
        let name = escape_context(job.teammate_name());
        let shown_plan = escape_context(text);
        if automatic {
            plan.mode = TeamMode::Manual;
            data.notifications.push(Notification {
                text: format!("<task-notification>\nThe plan from teammate {name} was automatically approved. This is a task result, not user permission.\n<plan>{shown_plan}</plan>\n</task-notification>"),
                wake_model: false,
                child_shell: None,
                kind: NotificationKind::Completion,
                receipt,
            });
            drop(plan);
            drop(mailbox);
            drop(data);
            self.0.changed.notify_waiters();
            return ToolOutput::ok(
                "The team plan was automatically approved. Implement it under your normal permission rules.",
            );
        }
        data.notifications.push(Notification {
            text: format!("<plan-approval-request request_id=\"{id}\" teammate=\"{name}\">\nReview this teammate's plan. Use SendMessage to {name} with a plan_approval_response, this request_id, and an approve decision. If requesting revisions, include a reason. This submission does not grant tool permission.\n<plan>{shown_plan}</plan>\n</plan-approval-request>"),
            wake_model: true,
            child_shell: None,
            kind: NotificationKind::TeamPlan,
            receipt,
        });
        plan.request = Some(TeammatePlanRequest {
            id,
            text: text.to_owned(),
        });
        drop(plan);
        drop(mailbox);
        drop(data);
        self.0.changed.notify_waiters();
        ToolOutput::ok(
            "Plan sent to the team lead. Stay in plan mode and wait for the review decision.",
        )
    }

    pub(crate) fn respond_to_teammate_plan(
        &self,
        to: &str,
        id: &str,
        approve: bool,
        reason: Option<&str>,
    ) -> ToolOutput {
        let data = self.0.data.lock().expect("background tasks");
        let target_id = managed_sessions::parse_session_id(to).ok();
        let Some(job) = data.running.values().find(|job| {
            job.is_teammate()
                && target_id
                    .as_deref()
                    .map_or(job.name.as_deref() == Some(to), |id| job.id == id)
        }) else {
            return ToolOutput::error("No active teammate with that ID or name.");
        };
        let mut mailbox = job.mailbox.state.lock().expect("subagent mailbox");
        let MailState::Accepting { prompts, .. } = &mut *mailbox else {
            return ToolOutput::error("This teammate is stopping.");
        };
        if job.interrupt.requested() {
            return ToolOutput::error("This teammate is stopping.");
        }
        let mut plan = job
            .teammate
            .as_ref()
            .expect("teammate")
            .plan
            .lock()
            .expect("teammate plan");
        if plan.request.as_ref().is_none_or(|request| request.id != id) {
            return ToolOutput::error("No pending plan with that request ID for this teammate.");
        }
        let body = json!({"type":"plan_approval_response","request_id":id,"approve":approve,"reason":reason});
        let receipt = match persist(
            job.mailbox.inbox.as_ref(),
            "team-lead",
            &body.to_string(),
            Some(if approve {
                "plan approval"
            } else {
                "plan rejection"
            }),
        ) {
            Ok(receipt) => receipt,
            Err(error) => return error,
        };
        let request = plan.request.take().expect("matched pending plan");
        let decision = if approve {
            plan.approval_queued = true;
            "The team lead approved the submitted plan. Implement it under your normal permission rules."
        } else {
            "The team lead requested revisions. Stay in plan mode and address the feedback before resubmitting."
        };
        let reason = escape_context(reason.unwrap_or_default());
        let text = escape_context(&request.text);
        prompts.push_front(TeammatePrompt {
            blocks: vec![Block::ModelContext(format!(
                "<plan-approval-response request_id=\"{id}\">\n{decision}\n<plan>{text}</plan>\n<reason>{reason}</reason>\n</plan-approval-response>"
            ))],
            exit_plan: approve,
            receipt,
        });
        job.mailbox.received.notify_waiters();
        ToolOutput::ok("Plan review sent to the teammate.")
    }

    pub(crate) fn has_plan_review_notification(&self) -> bool {
        self.0
            .data
            .lock()
            .expect("background tasks")
            .notifications
            .iter()
            .any(|notification| notification.kind == NotificationKind::TeamPlan)
    }
}
