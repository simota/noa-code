use std::collections::BTreeSet;
use std::sync::Arc;

use noa_code_agent::{AgentMessage, AgentMessageBody, Delegation, SendMessage, TeamMessageRole};
use noa_code_core::{Tool, ToolOutput};

use crate::managed_sessions::parse_session_id;

use super::super::followups::Followups;
use super::super::followups::authorize_message;
use super::super::forks::{ForkResumeContext, ForkResumes, cancelled_fork, cancelled_subagent};
use super::super::skill_runner::RestoreRun;
use super::super::store::{SavedAgent, Store};
use super::{DelegationScope, Delegator};

impl Delegator {
    pub(in crate::agent_profiles) fn message_tool(
        self: &Arc<Self>,
        scope: DelegationScope,
        team_role: Option<TeamMessageRole>,
        team_lead: Option<DelegationScope>,
    ) -> Box<dyn Tool> {
        let delegator = self.clone();
        let tool = Box::new(SendMessage::new(
            move |message: AgentMessage| {
                let delegator = delegator.clone();
                let scope = scope.clone();
                let team_lead = team_lead.clone();
                Box::pin(noa_code_tools::checkpoints::with_checkpoint(
                    None,
                    async move {
                        delegator
                            .send(&scope, message, team_role, team_lead.as_ref())
                            .await
                    },
                )) as Delegation
            },
            team_role,
        ));
        crate::tool_selection::with_live_permissions(tool, &self.settings.permissions)
    }

    async fn send(
        self: &Arc<Self>,
        scope: &DelegationScope,
        message: AgentMessage,
        team_role: Option<TeamMessageRole>,
        team_lead: Option<&DelegationScope>,
    ) -> ToolOutput {
        if self.background.spend().exhausted() {
            return ToolOutput::error(noa_code_agent::BUDGET_LIMIT_REACHED);
        }
        let message =
            match authorize_message(&self.settings.permissions, self.approve, message).await {
                Ok(message) => message,
                Err(outcome) => return outcome,
            };
        if self.background.spend().exhausted() {
            return ToolOutput::error(noa_code_agent::BUDGET_LIMIT_REACHED);
        }
        if let Err(error) = message.check_team_role(team_role) {
            return error;
        }
        let mut target = message.to;
        let text = match self.message_text(scope, &target, message.body) {
            Ok(text) => text,
            Err(output) => return output,
        };
        if let Some(sender) = scope.ancestors.last()
            && let Some(result) = self
                .background
                .send_team_message(sender, &target, &text)
                .await
        {
            return result;
        }
        if team_role == Some(TeamMessageRole::Teammate)
            && let Some(sender) = scope.ancestors.last()
            && let Some(lead) = team_lead
            && let Some(result) = self
                .revive_message(lead, &target, &text, Some(sender))
                .await
        {
            return result;
        }
        let Some(inbox) = scope.followups.as_ref() else {
            return ToolOutput::error("No active teammate with that ID or name.");
        };
        let storage = inbox.store();
        let forks = inbox.forks();
        let message = text.as_str();
        let (mut memory, saved, matching_forks) = loop {
            let running = self.background.matching(&target, &inbox.ancestors);
            let mut memory = Vec::new();
            let id = parse_session_id(&target).ok();
            inbox.find(id.as_deref(), &target, &mut memory);
            let matching_forks = forks
                .as_ref()
                .map_or_else(Vec::new, |forks| forks.matching(&target, id.as_deref()));
            let saved = match storage
                .as_ref()
                .map(|store| store.matching(&target, &inbox.ancestors))
                .transpose()
            {
                Ok(saved) => saved.unwrap_or_default(),
                Err(error) => {
                    return ToolOutput::error(format!("Cannot find saved subagent: {error}"));
                }
            };
            let ids: BTreeSet<_> = memory
                .iter()
                .map(|(_, id)| id)
                .chain(saved.iter().map(|agent| &agent.id))
                .chain(&matching_forks)
                .chain(running.iter().map(|job| &job.id))
                .collect();
            if ids.is_empty() {
                if team_role == Some(TeamMessageRole::Lead)
                    && let Some(result) = self.revive_message(scope, &target, message, None).await
                {
                    return result;
                }
                return ToolOutput::error("No subagent with that ID or name in this conversation.");
            }
            if ids.len() > 1 {
                return ToolOutput::error(
                    "Multiple subagents have that name. Send the message using an agent ID.",
                );
            }
            let Some(job) = running.into_iter().next() else {
                break (memory, saved, matching_forks);
            };
            if let Some(output) = job.deliver(message).await {
                return output;
            }
            target = job.id;
        };
        if let Some(id) = matching_forks.first() {
            return forks
                .expect("matched a conversation fork")
                .resume(id, message, self, false);
        }
        if let Some(saved) = saved.into_iter().next() {
            let storage = storage.expect("matched saved subagent");
            return self
                .send_to_saved(scope, inbox, (storage, forks), saved, message)
                .await;
        }
        let (inbox, id) = memory.pop().expect("matched live subagent");
        let _slot = match self.background.enter_inline_subagent(None) {
            Ok(slot) => slot,
            Err(error) => return error,
        };
        let Some(mut conversation) = inbox
            .agents
            .lock()
            .expect("subagent conversations")
            .remove(&id)
        else {
            return ToolOutput::error("This subagent is already running.");
        };
        if conversation.user_stopped {
            inbox.insert(id, conversation);
            return cancelled_subagent();
        }
        let output = conversation
            .followup(&id, message, self, scope.interrupt.clone(), None)
            .await;
        inbox.insert(id, conversation);
        output
    }

    fn message_text(
        &self,
        scope: &DelegationScope,
        target: &str,
        body: AgentMessageBody,
    ) -> Result<String, ToolOutput> {
        match body {
            AgentMessageBody::Text(text) => Ok(text),
            AgentMessageBody::ShutdownRequest { reason } => Err(self
                .background
                .request_teammate_shutdown(target, reason.as_deref())),
            AgentMessageBody::ShutdownResponse {
                request_id,
                approve,
                reason,
            } => {
                if target != "team-lead" {
                    return Err(ToolOutput::error("Send a shutdown response to team-lead."));
                }
                let sender = scope.ancestors.last().expect("teammate has a job ID");
                Err(self.background.respond_to_shutdown(
                    sender,
                    &request_id,
                    approve,
                    reason.as_deref(),
                ))
            }
            AgentMessageBody::PlanApprovalResponse {
                request_id,
                approve,
                reason,
            } => Err(self.background.respond_to_teammate_plan(
                target,
                &request_id,
                approve,
                reason.as_deref(),
            )),
        }
    }

    async fn send_to_saved(
        self: &Arc<Self>,
        scope: &DelegationScope,
        inbox: &Followups,
        (storage, forks): (Store, Option<Arc<ForkResumes>>),
        saved: SavedAgent,
        message: &str,
    ) -> ToolOutput {
        if saved.fork_description.is_some() {
            if saved.user_stopped {
                return cancelled_fork();
            }
            let Some(resumes) = forks else {
                return ToolOutput::error("Saved conversation forks are unavailable here.");
            };
            let source = match ForkResumeContext::from_request() {
                Ok(source) => source,
                Err(error) => return error,
            };
            return self.resume_saved_fork(saved, storage, resumes, message, source);
        }
        if saved.user_stopped {
            return cancelled_subagent();
        }
        let _slot = match self.background.enter_inline_subagent(None) {
            Ok(slot) => slot,
            Err(error) => return error,
        };
        noa_code_tools::with_skill_permissions(
            None,
            Box::pin(self.restore(scope, inbox, storage, saved, RestoreRun::Message(message))),
        )
        .await
    }
}
