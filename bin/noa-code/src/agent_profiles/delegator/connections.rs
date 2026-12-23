use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, RwLock};

use noa_code_agent::{
    Agent, FallbackModel, Interrupt, PlanningClient, SharedTool, SystemPromptUpdate,
};
use noa_code_core::ModelClient;
use noa_code_tools::AgentDefinition;
use noa_code_tools::memory::MemoryDirectory;

use crate::providers::{Backend, ClientCompaction};
use crate::tool_selection::Selection;
use crate::{mcp, model_worker, settings};

use super::super::child_skill::ChildSkillModel;
use super::super::selection::session_agent;
use super::super::store::McpProfile;
use super::{DelegationScope, Delegator};

impl Delegator {
    pub(super) fn subagent_system_update(&self) -> Arc<RwLock<SystemPromptUpdate>> {
        Arc::new(RwLock::new(SystemPromptUpdate {
            response_language: self.settings.response_language().map(Arc::from),
            ..SystemPromptUpdate::default()
        }))
    }

    pub(super) async fn profile_connections(
        &self,
        definition: &AgentDefinition,
        cwd: &Path,
        original_servers: Option<&BTreeSet<String>>,
        interrupt: Option<&Interrupt>,
    ) -> Result<Option<mcp::ProfileConnections>, &'static str> {
        let Some(parent) = &self.mcp else {
            return Ok(None);
        };
        if definition.mcp_servers.is_empty() {
            return Ok(None);
        }
        let mut profile = self.catalog.mcp_servers(definition);
        let entries;
        if let Some(servers) = original_servers {
            entries = profile
                .entries
                .iter()
                .filter(|entry| {
                    entry
                        .as_object()
                        .is_some_and(|entry| entry.keys().all(|name| servers.contains(name)))
                })
                .cloned()
                .collect::<Vec<_>>();
            profile.entries = &entries;
        }
        let opening = parent.profile_scope(profile, cwd, &self.settings);
        match interrupt {
            Some(interrupt) => interrupt
                .until(opening)
                .await
                .ok_or("The agent was stopped during MCP startup."),
            None => Ok(opening.await),
        }
    }

    pub(in crate::agent_profiles) async fn reconnect_profile(
        &self,
        kind: &str,
        binding: Option<&McpProfile>,
        agent: &mut Agent,
        worktree: bool,
        plan: bool,
        interrupt: Option<&Interrupt>,
    ) -> Result<Option<mcp::ProfileConnections>, &'static str> {
        let Some(binding) = binding.filter(|_| !plan && !self.settings.permissions.planning())
        else {
            return Ok(None);
        };
        let definitions = self.refresh_profiles();
        let Some(definition) = definitions
            .get(kind)
            .filter(|definition| binding.matches(definition))
        else {
            return Ok(None);
        };
        let mut selection = Selection::defaults();
        if selection
            .restrict(&session_agent(kind, definition))
            .is_err()
        {
            return Ok(None);
        }
        let connections = self
            .profile_connections(definition, &agent.cx.cwd, Some(&binding.servers), interrupt)
            .await?;
        if let Some(connections) = &connections {
            let parent = self.mcp.as_ref().filter(|_| !worktree);
            agent
                .tools
                .extend(connections.model_tools(parent).into_iter().filter(|tool| {
                    let name = tool.spec().name;
                    binding.tools.contains(&name) && selection.permits(&name)
                }));
        }
        Ok(connections)
    }

    pub(super) fn inherited_tools<'a>(
        &self,
        scope: &'a DelegationScope,
    ) -> impl Iterator<Item = SharedTool> + 'a + use<'a> {
        let mcp = if scope.model.is_none() {
            self.mcp
                .as_ref()
                .map_or_else(Vec::new, crate::mcp::Connections::model_tools)
        } else {
            Vec::new()
        };
        scope
            .tools
            .iter()
            .cloned()
            .chain(mcp.into_iter().map(SharedTool::from))
    }

    pub(super) fn compaction_mode(&self, model: &str, window: Option<u32>) -> ClientCompaction {
        if self.backend == Backend::Anthropic {
            self.compaction.subagent_mode(&self.settings, model, window)
        } else {
            ClientCompaction::Off
        }
    }

    pub(super) fn memory_for(
        &self,
        cwd: &Path,
        name: &str,
        definition: &AgentDefinition,
    ) -> Option<MemoryDirectory> {
        let enabled = self.settings.directories.instructions().map_or_else(
            || settings::memory::configured_enabled(&self.settings),
            settings::InstructionSettings::memory_configured,
        );
        enabled
            .then(|| self.catalog.profile_memory(cwd, name, definition))
            .flatten()
    }

    pub(in crate::agent_profiles) fn resumed_memory(
        &self,
        cwd: &Path,
        name: &str,
    ) -> Option<MemoryDirectory> {
        let profiles = self
            .catalog
            .refresh(&self.settings.permissions.additional_directories());
        self.memory_for(cwd, name, profiles.get(name)?)
    }

    pub(super) fn client(
        &self,
        name: &str,
        model: String,
        effort: String,
        compaction: ClientCompaction,
        split_pane: bool,
    ) -> (
        Box<dyn ModelClient>,
        Option<model_worker::Client>,
        ChildSkillModel,
    ) {
        let mut api = self.api.clone();
        api.fork_advisor_context();
        api.request_class = noa_code_anthropic::RequestClass::Subagent;
        let skill_model =
            ChildSkillModel::new(self.backend, &self.settings, model.clone(), effort.clone())
                .with_advisor_pairing(api.advisor_availability.pairing());
        api.turn_effort = Some(skill_model.turn_effort());
        api.model_diagnostics = api
            .model_diagnostics
            .as_deref()
            .map(|diagnostics| Arc::new(diagnostics.for_agent(name)));
        let settings = model_worker::Settings {
            backend: self.backend,
            api,
            model: model.clone(),
            effort,
            compaction,
            thinking: self.settings.apply_thinking_preference(self.thinking),
            cache_ttl: self.settings.subagent_prompt_cache_ttl(),
        };
        let (client, worker) = if split_pane {
            let worker = model_worker::Client::new(settings);
            (
                Box::new(worker.clone()) as Box<dyn ModelClient>,
                Some(worker),
            )
        } else {
            (settings.client(), None)
        };
        (
            Box::new(PlanningClient::new(
                FallbackModel { model, client },
                None,
                || false,
            )),
            worker,
            skill_model,
        )
    }
}
