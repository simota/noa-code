use std::io;
use std::sync::Arc;

use noa_code_agent::{SavedSession, SessionAgent, SessionResume, TeamMessageRole};
use noa_code_core::{StopReason, Tool, ToolOutput};
use noa_code_tools::{ClaudePermissionMode, WorktreePaths};

use crate::providers::{Backend, requires_explicit_model};
use crate::{background_tasks, runtime};

use super::super::followups::Followups;
use super::super::observer::QuietAgent;
use super::super::profile_context::apply_memory_prompt;
use super::super::report::finish_worktree;
use super::super::revival::{resumed_subagent_transcript, run_saved};
use super::super::skill_runner::RestoreRun;
use super::super::store::{SavedAgent, Store};
use super::super::teammate_tools::readonly_tool;
use super::{DelegationScope, Delegator, ParentModel};

impl Delegator {
    pub(in crate::agent_profiles) async fn restore(
        self: &Arc<Self>,
        scope: &DelegationScope,
        inbox: &Followups,
        store: Store,
        mut saved: SavedAgent,
        run: RestoreRun<'_>,
    ) -> ToolOutput {
        let from_user = matches!(&run, RestoreRun::UserPrompt { .. });
        let (message, job, arrival, shells) = match run {
            RestoreRun::Message(message) => (Some(message), None, None, Vec::new()),
            RestoreRun::UserPrompt { message, job } => (Some(message), Some(job), None, Vec::new()),
            RestoreRun::Carried(run) => (None, Some(run.job), Some(run.arrival), run.shells),
        };
        let rules = &self.settings.permissions;
        let teammate = job.as_ref().is_some_and(background_tasks::Job::is_teammate);
        let split_pane = job
            .as_ref()
            .is_some_and(background_tasks::Job::has_teammate_pane);
        let depth = saved.ancestors.len() - inbox.ancestors.len() + 1;
        if depth > scope.remaining {
            return ToolOutput::error(
                "The saved subagent is beyond the current delegation depth limit.",
            );
        }
        let session = match open_saved(&store, &saved.id, arrival.is_some()).await {
            Ok(session) => session,
            Err(error) => return error,
        };
        let snapshot = session.snapshot();
        let config = &snapshot.config;
        let (profile, original, worktree) = match self
            .check_saved(snapshot, &saved, job.as_ref(), arrival.is_some())
            .await
        {
            Ok(checked) => checked,
            Err(error) => return error,
        };
        let plan = !teammate
            && (scope.plan
                || rules.active_mode() != Some(ClaudePermissionMode::Auto)
                    && config.permissions == ClaudePermissionMode::Plan.name());
        let inherited: Vec<_> = self
            .inherited_tools(scope)
            .filter(|tool| {
                let name = tool.spec().name;
                original.contains(&name)
                    && saved
                        .mcp
                        .as_ref()
                        .is_none_or(|binding| !binding.tools.contains(&name))
                    && (teammate || !rules.planning() || readonly_tool(&name))
            })
            .collect();
        let inherited = match &worktree {
            Some(paths) => self.worktree_tools(inherited, paths, false),
            None => inherited,
        };
        let (inherited, mut tools) = self.teammate_scoped(inherited, teammate);
        let remaining = scope.remaining - depth;
        let can_send = scope.can_send && original.iter().any(|name| name == "SendMessage");
        if let Some(job) = job.as_ref().filter(|_| teammate)
            && self.selection.permits("ExitPlanMode")
            && original.iter().any(|name| name == "ExitPlanMode")
        {
            tools.push(self.plan_tool(job, can_send));
        }
        if remaining > 0 || teammate && can_send {
            let children = Followups {
                directory: inbox.directory.clone(),
                ancestors: saved
                    .ancestors
                    .iter()
                    .cloned()
                    .chain([saved.id.clone()])
                    .collect(),
                ..Followups::default()
            };
            let child_scope = DelegationScope {
                tools: inherited.into(),
                model: Some(ParentModel {
                    model: config.model.clone(),
                    effort: config.effort.clone(),
                    explicit_effort: saved.explicit_effort.clone(),
                }),
                remaining,
                worktree: worktree.clone(),
                ancestors: children.ancestors.clone(),
                followups: Some(children),
                can_send,
                interrupt: scope.interrupt.clone(),
                plan,
            };
            if can_send {
                tools.push(self.message_tool(
                    child_scope.clone(),
                    teammate.then_some(TeamMessageRole::Teammate),
                    teammate.then(|| scope.clone()),
                ));
            }
            if remaining > 0 && original.iter().any(|name| name == "Agent") {
                self.push_agent_tool(&mut tools, child_scope, teammate);
            }
        }
        let kind = profile.name.clone();
        let compaction = self.compaction_mode(&config.model, saved.auto_compact_window);
        let (client, conversation_worker, skill_model) = self.client(
            &kind,
            config.model.clone(),
            config.effort.clone(),
            compaction,
            split_pane,
        );
        let mut agent = self.subagent(
            client,
            tools,
            config.system.clone(),
            worktree.as_ref(),
            config.cwd.clone(),
            saved.max_turns,
        );
        let mut session = match session.activate() {
            Ok(session) => session,
            Err(error) => {
                return ToolOutput::error(format!("Cannot recover saved subagent: {error}"));
            }
        };
        let messages = std::mem::take(&mut session.messages);
        let stop = session.stop.take();
        let lease = if let Some(recorded) = &mut saved.worktree {
            let lease = match self.acquire_worktree(recorded).await {
                Ok(lease) => lease,
                Err(error) => return error,
            };
            if let Err(error) = store.update(&saved) {
                let (note, _) = finish_worktree(Some(lease), false).await;
                return ToolOutput::error(format!(
                    "Cannot save subagent worktree state: {error}{note}"
                ));
            }
            Some(lease)
        } else {
            None
        };
        let interrupt = scope.interrupt.clone().or_else(runtime::active_interrupt);
        let connections = match self
            .reconnect_profile(
                &kind,
                saved.mcp.as_ref(),
                &mut agent,
                worktree.is_some(),
                plan,
                interrupt.as_ref(),
            )
            .await
        {
            Ok(connections) => connections,
            Err(error) => {
                let (note, _) = finish_worktree(lease, false).await;
                return ToolOutput::error(format!("{error}{note}"));
            }
        };
        let mut observer = QuietAgent::new(
            scope.interrupt.clone(),
            job,
            plan,
            self.background.clone(),
            self.shutdown.clone(),
        )
        .with_profile_hooks(
            self.catalog
                .resumed_profile_hooks(&kind, &rules.additional_directories()),
        )
        .with_usage_context(self, connections.as_ref());
        observer.subagent_transcript =
            resumed_subagent_transcript(saved.parent_tool_use_id.as_deref());
        let origin = worktree
            .as_ref()
            .map_or(agent.cx.cwd.as_path(), |paths| &paths.origin);
        observer.memory = apply_memory_prompt(&agent, rules, self.resumed_memory(origin, &kind));
        observer.arrival = arrival;
        observer.carried_shells = shells;
        observer.conversation_worker = conversation_worker;
        observer.skill_model = Some(skill_model);
        observer.skill_shell = self.skill_shell(worktree.as_ref());
        if from_user && saved.user_stopped {
            saved.user_stopped = false;
            if let Err(error) = store.update(&saved) {
                drop(connections);
                let (note, _) = finish_worktree(lease, false).await;
                return ToolOutput::error(format!(
                    "Cannot save the subagent's resume state: {error}{note}"
                ));
            }
        }
        run_saved(
            &agent,
            &mut saved,
            &kind,
            message,
            (messages, stop),
            (&store, &mut session.into_journal()),
            (lease, observer, connections),
        )
        .await
    }

    async fn check_saved<'a>(
        &self,
        snapshot: &'a SavedSession,
        saved: &SavedAgent,
        job: Option<&background_tasks::Job>,
        carried: bool,
    ) -> Result<(&'a SessionAgent, &'a Vec<String>, Option<WorktreePaths>), ToolOutput> {
        let rules = &self.settings.permissions;
        let teammate = job.is_some_and(background_tasks::Job::is_teammate);
        let split_pane = job.is_some_and(background_tasks::Job::has_teammate_pane);
        let transferable = teammate && snapshot.stop == Some(StopReason::EndTurn)
            || snapshot.stop == Some(StopReason::Continue)
                && snapshot.context.remaining_model_requests.is_some();
        if carried && !transferable {
            return Err(ToolOutput::error(
                "The carried subagent has no pending turn to resume.",
            ));
        }
        let config = &snapshot.config;
        let policy = if teammate {
            let saved_mode = config.permissions.parse::<ClaudePermissionMode>().ok();
            rules
                .with_teammate_permissions(split_pane, move |_| saved_mode, async {
                    rules.subagent_policy(self.permissions, &self.protected)
                })
                .await
        } else {
            rules.subagent_policy(self.permissions, &self.protected)
        };
        if saved.policy != policy {
            return Err(ToolOutput::error(
                "Cannot resume this subagent because its permission settings have changed.",
            ));
        }
        let Some(profile) = &config.agent else {
            return Err(ToolOutput::error(
                "Saved subagent has no tool configuration.",
            ));
        };
        if job.is_some_and(|job| job.agent_type != profile.name) {
            return Err(ToolOutput::error(
                "The carried subagent profile does not match its saved history.",
            ));
        }
        let worktree = saved.worktree.as_ref().map(|recorded| WorktreePaths {
            origin: recorded.origin.clone(),
            root: recorded.root.clone(),
        });
        let cwd_matches = worktree.as_ref().map_or_else(
            || {
                config.cwd == self.cwd
                    && config.cwd.canonicalize().is_ok_and(|path| path == self.cwd)
            },
            |paths| config.cwd == paths.root,
        );
        if !cwd_matches || config.provider != self.backend.name() {
            return Err(ToolOutput::error(
                "The saved subagent belongs to a different workspace or provider.",
            ));
        }
        if !self.selection.permits_agent(&profile.name) {
            return Err(ToolOutput::error(
                "The saved subagent type is disabled by the active tool selection.",
            ));
        }
        if carried && !rules.permits_agent(&profile.name) {
            return Err(ToolOutput::rejected(
                "The carried subagent is denied by Claude Code settings.",
            ));
        }
        if !carried && let Err(outcome) = rules.authorize_agent(&profile.name, self.approve) {
            return Err(outcome);
        }
        if (self.backend == Backend::Anthropic && !self.settings.allows_model(&config.model))
            || (requires_explicit_model(&config.model)
                && self.model.read().expect("session model selection").0 != config.model)
        {
            return Err(ToolOutput::error(
                "The saved subagent's model is unavailable under the current model settings.",
            ));
        }
        let Some(original) = &profile.tools else {
            return Err(ToolOutput::error(
                "Saved subagent has no original tool list.",
            ));
        };
        Ok((profile, original, worktree))
    }
}

async fn open_saved(store: &Store, id: &str, carried: bool) -> Result<SessionResume, ToolOutput> {
    let transcript = store.transcript(id);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match SessionResume::open(&transcript) {
            Ok(session) => break Ok(session),
            Err(error)
                if carried
                    && error.kind() == io::ErrorKind::WouldBlock
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            Err(error) => {
                break Err(ToolOutput::error(format!(
                    "Cannot open saved subagent: {error}"
                )));
            }
        }
    }
}
