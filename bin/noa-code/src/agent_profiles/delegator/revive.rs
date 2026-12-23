use std::sync::Arc;

use noa_code_agent::{DelegatedTask, SessionConfig, SharedTool};
use noa_code_core::{ModelClient, ToolOutput};
use noa_code_tools::{AgentDefinition, AgentSource, WorktreePaths};

use crate::background_tasks;
use crate::providers::{Backend, ClientCompaction, requires_explicit_model};

use super::super::child_skill::ChildSkillModel;
use super::super::forks::{
    ConversationFork, ForkAction, ForkCheckout, ForkResumeContext, ForkResumes, ForkRun,
    conversation_fork_tool,
};
use super::super::revival::{Revival, RevivalHistory, resumed_subagent_transcript};
use super::super::store::{SavedAgent, Store};
use super::run::AgentRun;
use super::{DelegationScope, Delegator};

impl Delegator {
    pub(in crate::agent_profiles) fn resume_saved_fork(
        self: &Arc<Self>,
        mut saved: SavedAgent,
        store: Store,
        resumes: Arc<ForkResumes>,
        message: &str,
        source: ForkResumeContext,
    ) -> ToolOutput {
        if !self.settings.background_tasks_enabled()
            || !source.from_user && !self.permits_agent("fork")
        {
            return ToolOutput::rejected(
                "Conversation forks are unavailable under the active settings.",
            );
        }
        if saved.policy != self.fork_policy() {
            return ToolOutput::error(
                "Cannot resume this fork because its permission settings have changed.",
            );
        }
        let parent = source.parent;
        let (config, read_state) = match noa_code_agent::Session::read(&store.transcript(&saved.id))
            .and_then(|session| Ok((session.config, store.load_read_state(&saved.id)?)))
        {
            Ok(restored) => restored,
            Err(error) => {
                return ToolOutput::error(format!(
                    "Cannot reopen the saved conversation fork: {error}"
                ));
            }
        };
        let cwd_matches = saved.worktree.as_ref().map_or_else(
            || config.cwd == self.cwd,
            |worktree| config.cwd == worktree.root,
        );
        if !cwd_matches || config.provider != self.backend.name() {
            return ToolOutput::error(
                "The saved fork belongs to a different workspace or provider.",
            );
        }
        let Some(original) = config
            .agent
            .as_ref()
            .filter(|agent| agent.name == "fork")
            .and_then(|agent| agent.tools.as_ref())
        else {
            return ToolOutput::error("The saved fork has no original tool configuration.");
        };
        let (model, effort) = self.model.read().expect("session model selection").clone();
        let current_model = parent.model.as_deref().unwrap_or(&model);
        let request_model = self.settings.request_model(
            self.backend,
            &config.model,
            self.settings.permissions.planning(),
        );
        if (self.backend == Backend::Anthropic && !self.settings.allows_model(&config.model))
            || (requires_explicit_model(&config.model) && current_model != config.model)
        {
            return ToolOutput::error(
                "The saved fork's model is unavailable under the current model settings.",
            );
        }
        let effort = parent.client.request_effort().unwrap_or(effort);
        let mut skill_model = ChildSkillModel::new(
            self.backend,
            &self.settings,
            config.model.clone(),
            config.effort.clone(),
        );
        let client = if current_model == request_model && effort == config.effort {
            skill_model.inherit_client(&parent.client)
        } else {
            self.fresh_fork_client(&config, &request_model, &mut skill_model)
        };
        let mut tools: Vec<_> = original
            .iter()
            .filter_map(|name| {
                parent
                    .tools
                    .iter()
                    .find(|tool| tool.spec().name == *name)
                    .cloned()
                    .map(SharedTool::from)
                    .map(conversation_fork_tool)
            })
            .collect();
        let checkout = saved.worktree.take().map(|recorded| {
            let paths = WorktreePaths {
                origin: recorded.origin.clone(),
                root: recorded.root.clone(),
            };
            let inherited = std::mem::take(&mut tools)
                .into_iter()
                .map(SharedTool::from)
                .collect();
            let tools = self.worktree_tools(inherited, &paths, true).into();
            ForkCheckout { recorded, tools }
        });
        let fork = ForkRun {
            description: saved
                .fork_description
                .take()
                .expect("saved conversation fork"),
            name: saved.name,
            store: Some(store),
            checkout,
            user_stopped: saved.user_stopped,
            conversation: ConversationFork {
                skill_shell: self.skill_shell(None),
                skill_model: Some(skill_model),
                agent: self.fork_agent(
                    (request_model.into_owned(), client),
                    tools,
                    parent.system.clone(),
                    config.cwd.clone(),
                    saved.max_turns,
                ),
                config,
                history: (Vec::new(), None),
                compaction: None,
                read_state,
                memory: source.memory,
                hooks: source.hooks,
                parent_tool_use_id: saved.parent_tool_use_id,
                usage: source.usage,
                planning: self.settings.permissions.planning(),
                policy: Some(saved.policy),
            },
        };
        let spec = fork.spawn(saved.id, None);
        let tasks = self.background.clone();
        let shutdown = self.shutdown.clone();
        let action = ForkAction::Resume(self.clone());
        self.background.launch(spec, |job| {
            Box::pin(fork.run(message.to_owned(), job, (tasks, shutdown, resumes), action))
        })
    }

    pub(super) async fn revive_message(
        self: &Arc<Self>,
        scope: &DelegationScope,
        target: &str,
        text: &str,
        sender_id: Option<&str>,
    ) -> Option<ToolOutput> {
        if !self.can_launch_teammates(scope) {
            return None;
        }
        let id = self.background.stopped_teammate_id(target)?;
        let inbox = scope.followups.as_ref()?;
        let revival = match inbox.revival(&id) {
            Some(revival) => revival,
            None => match Revival::from_saved(inbox.store()?, &id) {
                Ok(revival) => revival?,
                Err(error) => {
                    return Some(ToolOutput::error(format!(
                        "Cannot reopen teammate history: {error}"
                    )));
                }
            },
        };
        Some(
            self.settings
                .permissions
                .with_teammate_permissions(false, |lead| lead, async {
                    self.revive(
                        scope,
                        id,
                        revival,
                        background_tasks::TeammateRevival { sender_id, text },
                    )
                })
                .await,
        )
    }

    fn revive(
        self: &Arc<Self>,
        scope: &DelegationScope,
        id: String,
        revival: Revival,
        message: background_tasks::TeammateRevival<'_>,
    ) -> ToolOutput {
        let rules = &self.settings.permissions;
        if scope.remaining == 0 {
            return ToolOutput::error("The teammate exceeds the current delegation depth limit.");
        }
        if !self.selection.permits_agent(&revival.kind) {
            return ToolOutput::error(
                "The teammate's agent type is disabled by the active tool selection.",
            );
        }
        if let Err(error) = rules.authorize_agent(&revival.kind, self.approve) {
            return error;
        }
        let workspace = revival
            .worktree
            .as_ref()
            .map_or(&revival.cwd, |paths| &paths.origin);
        if !workspace
            .canonicalize()
            .is_ok_and(|path| path == *workspace)
        {
            return ToolOutput::error("The teammate's original working directory is unavailable.");
        }
        if self.backend == Backend::Anthropic && !self.settings.allows_model(&revival.model.model) {
            return ToolOutput::error(
                "The teammate's original model is unavailable under the current model settings.",
            );
        }
        let (definition, notice) = self.revival_definition(&revival);
        let transcript = match &revival.history {
            RevivalHistory::Saved(store) => Some(store.transcript(&id)),
            RevivalHistory::Memory(..) => None,
        };
        let spawn = background_tasks::Spawn {
            id,
            description: revival.description.clone(),
            name: Some(revival.name.clone()),
            agent_type: revival.kind.clone(),
            ancestors: Vec::new(),
            depth: 1,
            limit: Some(self.settings.concurrent_subagents()),
            transcript,
            skill: None,
        };
        let task = DelegatedTask {
            agent: revival.kind.clone(),
            agent_was_explicit: revival.profile.is_some(),
            description: revival.description.clone(),
            name: Some(revival.name.clone()),
            prompt: String::new(),
            model: None,
            effort: None,
            worktree: false,
            background: true,
        };
        let profile = revival.profile.clone();
        let planning = rules.planning();
        let start = self.background_run(
            task,
            definition,
            revival.cwd.clone(),
            scope.clone(),
            AgentRun {
                subagent_transcript: resumed_subagent_transcript(
                    revival.parent_tool_use_id.as_deref(),
                ),
                revival: Some(revival),
                ..AgentRun::default()
            },
        );
        let mut output = self
            .background
            .revive_teammate(spawn, profile, planning, message, start);
        if !output.is_error
            && let Some(notice) = notice
        {
            output.content.push('\n');
            output.content.push_str(notice);
        }
        output
    }

    pub(in crate::agent_profiles) fn revival_definition(
        &self,
        revival: &Revival,
    ) -> (AgentDefinition, Option<&'static str>) {
        let profiles = self.refresh_profiles();
        let trusted = revival.source != AgentSource::Workspace
            || revival
                .workspace_root
                .as_deref()
                .is_some_and(|root| self.catalog.trusts_workspace_root(root));
        let definition = profiles.get(&revival.kind).filter(|definition| {
            definition.source == revival.source
                && definition.workspace_hook_root == revival.workspace_root
        });
        if trusted && let Some(definition) = definition {
            let mut definition = definition.clone();
            definition.isolation = None;
            return (definition, None);
        }
        let mut fallback = AgentDefinition::builtin("general-purpose").expect("builtin team agent");
        fallback.tools = Some(Vec::new());
        let notice = if trusted {
            "Its agent definition was not restored because the original definition is unavailable. It has the team tools."
        } else {
            "Its agent definition was not restored because its workspace has no saved trust. It has the team tools."
        };
        (fallback, Some(notice))
    }

    fn fresh_fork_client(
        &self,
        config: &SessionConfig,
        request_model: &str,
        skill_model: &mut ChildSkillModel,
    ) -> Box<dyn ModelClient> {
        let compaction = if config.compaction {
            self.compaction_mode(request_model, None)
        } else {
            ClientCompaction::Off
        };
        let mut api = self.api.clone();
        api.fork_advisor_context();
        skill_model.advisor_pairing = Some(api.advisor_availability.pairing().clone());
        api.turn_effort = Some(skill_model.turn_effort());
        self.backend.compacting_client(
            api,
            request_model.to_string(),
            config.effort.clone(),
            compaction,
            self.settings.apply_thinking_preference(self.thinking),
            (self.settings.prompt_cache_ttl(), None),
        )
    }
}
