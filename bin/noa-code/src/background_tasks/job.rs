use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, MutexGuard};

use noa_code_agent::Interrupt;
use noa_code_core::Message;
use noa_code_tools::ClaudePermissionMode;
use serde_json::{Value, json};

use super::mail::TeamMail;
use super::teammates::{CarriedTeammate, TeamMode, Teammate, TeammatePlan};
use super::{Job, Kind, LiveSubagent, MailState, Mailbox, Spawn, SubagentStop, agent_handoff};
use crate::{team_panes, tui};

impl Job {
    pub(super) fn agent(
        spec: &Spawn,
        mailbox: Mailbox,
        teammate: Option<Arc<Teammate>>,
        backgrounded: bool,
    ) -> Self {
        let subagent = teammate.is_none().then(LiveSubagent::default);
        Self {
            id: spec.id.clone(),
            interrupt: Interrupt::default(),
            label: spec
                .name
                .clone()
                .unwrap_or_else(|| spec.description.clone()),
            name: spec.name.clone(),
            description: spec.description.clone(),
            agent_type: spec.agent_type.clone(),
            ancestors: spec.ancestors.clone(),
            skill: spec.skill.clone(),
            mailbox: Arc::new(mailbox),
            kind: Kind::Agent,
            backgrounded: Arc::new(AtomicBool::new(backgrounded)),
            teammate,
            subagent,
            output_path: None,
            child_shell: None,
            shell_process: None,
            mcp: None,
            handoff: Some(Arc::new(agent_handoff::Control::default())),
        }
    }

    pub(super) fn background_start(&self, depth: usize) -> Value {
        let mut started = json!({
            "type": "system", "subtype": "task_started", "task_id": self.id,
            "description": self.description, "task_type": "local_agent",
            "subagent_type": self.agent_type, "is_backgrounded": true,
            "spawn_depth": depth
        });
        if let Some(parent) = self.ancestors.last() {
            started["parent_task_id"] = json!(parent);
        }
        started
    }

    pub(crate) fn is_teammate(&self) -> bool {
        self.teammate.is_some()
    }

    pub(crate) fn has_teammate_pane(&self) -> bool {
        self.teammate
            .as_ref()
            .is_some_and(|teammate| teammate.pane.lock().expect("teammate pane").is_some())
    }

    pub(super) fn pane_ready_for_handoff(&self) -> bool {
        self.teammate.as_ref().is_none_or(|teammate| {
            teammate
                .pane
                .lock()
                .expect("teammate pane")
                .as_ref()
                .is_none_or(team_panes::Pane::ready_for_handoff)
        })
    }

    pub(super) fn carried_teammate(&self) -> Option<CarriedTeammate> {
        let teammate = self.teammate.as_ref()?;
        let mailbox = self.mailbox.state.lock().expect("subagent mailbox");
        let MailState::Transferring(previous) = &*mailbox else {
            unreachable!("carried teammate mailbox")
        };
        let MailState::Accepting {
            messages,
            prompts,
            shutdown_request,
        } = previous.as_ref()
        else {
            unreachable!("carried teammate messages")
        };
        Some(CarriedTeammate {
            profile: teammate.profile.clone(),
            plan: teammate.plan().clone(),
            idle: self.is_idle(),
            mail: TeamMail {
                messages: messages.clone(),
                prompts: prompts.clone(),
                shutdown_request: shutdown_request.clone(),
            },
            pane: teammate
                .pane
                .lock()
                .expect("teammate pane")
                .as_ref()
                .map(team_panes::Pane::carry),
        })
    }

    pub(crate) fn idle_candidate(&self) -> Option<&str> {
        if !self.is_teammate() {
            return None;
        }
        let state = self.mailbox.state.lock().expect("subagent mailbox");
        match &*state {
            MailState::Accepting {
                messages, prompts, ..
            } if messages.is_empty() && prompts.is_empty() => self.name.as_deref(),
            _ => None,
        }
    }

    pub(super) fn teammate_plan(&self) -> MutexGuard<'_, TeammatePlan> {
        self.teammate.as_ref().expect("teammate").plan()
    }

    pub(super) fn status(&self, awaiting_approval: bool) -> &'static str {
        if self.interrupt.requested() || self.is_shutting_down() {
            "stopping"
        } else if self
            .mcp
            .as_ref()
            .is_some_and(|task| task.question.is_deferred())
        {
            "awaiting input"
        } else if awaiting_approval {
            "awaiting approval"
        } else if self.is_idle() {
            "idle"
        } else {
            "running"
        }
    }

    pub(crate) fn is_idle(&self) -> bool {
        self.teammate
            .as_ref()
            .is_some_and(|teammate| teammate.idle.load(Ordering::Acquire))
    }

    pub(crate) fn mark_working(&self) {
        if let Some(teammate) = &self.teammate {
            let mut plan = teammate.plan();
            if let Some(mode) = plan.next_mode.take() {
                plan.mode = mode;
            }
            teammate.idle.store(false, Ordering::Release);
        }
    }

    pub(crate) fn teammate_permission_mode(
        &self,
        lead: Option<ClaudePermissionMode>,
    ) -> ClaudePermissionMode {
        self.teammate_plan().mode.effective(lead)
    }

    pub(crate) fn next_teammate_permission_mode(&self) -> ClaudePermissionMode {
        let plan = self.teammate_plan();
        plan.next_mode.unwrap_or(plan.mode).effective(None)
    }

    pub(crate) fn cycle_teammate_permission_mode(
        &self,
    ) -> Result<ClaudePermissionMode, &'static str> {
        let mailbox = self.mailbox.state.lock().expect("subagent mailbox");
        if !matches!(*mailbox, MailState::Accepting { .. }) || self.interrupt.requested() {
            return Err("This teammate is stopping or has stopped.");
        }
        let mut plan = self.teammate_plan();
        let next = match plan.next_mode.unwrap_or(plan.mode) {
            TeamMode::Manual => TeamMode::AcceptEdits,
            TeamMode::AcceptEdits => TeamMode::ReviewPlan,
            TeamMode::ReviewPlan | TeamMode::AutoApprovePlan => TeamMode::Manual,
        };
        plan.next_mode = Some(next);
        if !next.planning() {
            plan.request = None;
        }
        Ok(next.effective(None))
    }

    pub(crate) fn teammate_name(&self) -> &str {
        self.name.as_deref().expect("named teammate")
    }

    pub(crate) fn teammate_transcript(&self) -> Option<&tui::transcript::Live> {
        self.teammate.as_ref().map(|teammate| &teammate.transcript)
    }

    pub(crate) fn transcript(&self) -> Option<&tui::transcript::Live> {
        self.subagent
            .as_ref()
            .map(|fork| &fork.transcript)
            .or_else(|| self.teammate_transcript())
    }

    pub(crate) fn seed_transcript(&self, history: &[Message]) {
        if let Some(subagent) = &self.subagent {
            subagent.transcript.seed_history(history);
        }
    }

    pub(crate) fn finish_subagent(&self) -> bool {
        let Some(subagent) = &self.subagent else {
            return false;
        };
        let mut stop = subagent.stop.lock().expect("subagent stop state");
        matches!(
            std::mem::replace(&mut *stop, SubagentStop::Finished),
            SubagentStop::UserStopped
        )
    }

    pub(super) fn request_stop(&self, from_user: bool) -> bool {
        if let Some(fork) = &self.subagent {
            let mut stop = fork.stop.lock().expect("subagent stop state");
            if matches!(*stop, SubagentStop::Finished) {
                return false;
            }
            if from_user {
                *stop = SubagentStop::UserStopped;
            }
            self.interrupt.request();
        } else {
            self.interrupt.request();
        }
        if let Some(call) = &self.mcp {
            call.forget();
            call.call.stop();
        }
        true
    }

    pub(super) fn is_stoppable_subagent(&self) -> bool {
        self.kind == Kind::Agent && !self.is_teammate() && !self.interrupt.requested()
    }

    pub(crate) fn write_pane_response(&self, text: &str) {
        if let Some(teammate) = &self.teammate
            && let Some(pane) = teammate.pane.lock().expect("teammate pane").as_ref()
            && let Err(error) = pane.write_response(text)
        {
            eprintln!("Cannot write to the teammate pane: {error}");
        }
    }

    pub(crate) fn teammate_status(&self) -> &'static str {
        let state = self.mailbox.state.lock().expect("subagent mailbox");
        match &*state {
            MailState::Finished => "stopped",
            MailState::Closing | MailState::ShuttingDown(_) | MailState::Transferring(_) => {
                "stopping"
            }
            MailState::Accepting { .. } if self.interrupt.requested() => "stopping",
            MailState::Accepting { .. }
                if self
                    .teammate
                    .as_ref()
                    .is_some_and(|teammate| teammate.plan().request.is_some()) =>
            {
                "awaiting plan review"
            }
            MailState::Accepting { .. } if self.is_idle() => "idle",
            MailState::Accepting { .. } => "working",
        }
    }
}
