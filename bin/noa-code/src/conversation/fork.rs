use std::io::{self, IsTerminal};
use std::path::PathBuf;

use noa_code_agent::{Agent, SessionConfig};
use noa_code_core::ToolContext;
use noa_code_tools::Approval;
use serde_json::Value;

use crate::providers::{Api, Backend};
use crate::runtime::Runtime;
use crate::settings::DirectorySettings;
use crate::startup_input::sdk_transcript_path;
use crate::{
    agent_profiles, auto_permission, background_tasks, mcp, model_controls, runtime, sdk_hooks,
    settings,
};

pub(crate) struct ForkSource<'a, 'settings> {
    pub(crate) runtime: &'a Runtime,
    pub(crate) config: &'a SessionConfig,
    pub(crate) model_controls: &'a model_controls::Controls<'settings>,
    pub(crate) provider: Backend,
    pub(crate) api: &'a Api,
    pub(crate) mcp: &'a mcp::Connections,
    pub(crate) directories: &'a DirectorySettings,
    pub(crate) background: &'a background_tasks::Tasks,
    pub(crate) rules: &'a noa_code_tools::PermissionRules,
    pub(crate) transcript: Option<PathBuf>,
    pub(crate) read_state: noa_code_tools::ReadState,
    pub(crate) usage: noa_code_agent::UsageRecorder,
    pub(crate) auto_compaction: bool,
}

impl ForkSource<'_, '_> {
    pub(crate) fn build(
        &self,
        history: runtime::History,
        compaction: Option<noa_code_agent::ContextCompaction>,
        mcp_tools: impl IntoIterator<Item = Box<dyn noa_code_core::Tool>>,
        approve: Approval,
        policy: Option<u64>,
    ) -> io::Result<agent_profiles::ConversationFork> {
        let parent = &self.runtime.agent;
        let mut config = self.config.clone();
        let settings = self.model_controls.settings;
        let mut api = self.api.clone();
        api.fork_advisor_context();
        let skill_model = agent_profiles::ChildSkillModel::new(
            self.provider,
            settings,
            config.model.clone(),
            config.effort.clone(),
        )
        .with_advisor_pairing(api.advisor_availability.pairing());
        api.turn_effort = Some(skill_model.turn_effort());
        let (client, fallback) = self.model_controls.clients(self.provider, &api, &config);
        let tools = self.runtime.forks.tools().chain(mcp_tools).collect();
        let agent = Agent {
            client,
            fallback,
            tools,
            system: parent.system_prompt().into_owned(),
            system_update: Default::default(),
            file_instructions: parent.file_instructions.clone(),
            cx: ToolContext {
                cwd: parent.cx.cwd.clone(),
            },
            additional_directories: self.rules.additional_directories(),
            max_turns: parent.max_turns,
            retry: parent.retry,
        };
        config.agent = Some(noa_code_agent::SessionAgent {
            name: "fork".into(),
            tools: Some(agent.tools.iter().map(|tool| tool.spec().name).collect()),
            disallowed_tools: Vec::new(),
        });
        let read_state = noa_code_tools::ReadState::default();
        read_state.restore_snapshot(&Value::Array(self.read_state.snapshot()?))?;
        let session_id = self.directories.ensure_hook_session()?;
        let approval_terminal = io::stdin().is_terminal() && io::stderr().is_terminal();
        let auto_classifier = self
            .runtime
            .permissions
            .needs_auto_classifier(approval_terminal)
            .then(|| {
                let policy = settings.auto_mode_policy(None);
                self.rules.set_classify_all_shell(policy.classify_all_shell);
                auto_permission::Classifier::for_session(
                    self.provider,
                    self.api.clone(),
                    settings,
                    &config.model,
                    self.background.clone(),
                    policy,
                )
            });
        let hooks = sdk_hooks::Hooks::default().tool_interceptor(true, self.directories, || {
            sdk_hooks::ToolSession {
                host: None,
                transcript_path: sdk_transcript_path(&session_id, self.transcript.as_deref()),
                cwd: parent.cx.cwd.clone(),
                permissions: self.runtime.permissions.clone(),
                rules: settings.permissions.clone(),
                permission_host: false,
                mcp_permission_prompt: None,
                deny_unanswered_permissions: false,
                approve,
                print: false,
                approval_terminal,
                mcp: self.mcp.clone(),
                agent_type: self.config.agent.as_ref().map(|agent| agent.name.clone()),
                background: self.background.clone(),
                stop_hook_cap: settings.stop_hook_cap(),
                auto_classifier,
                auto_fallback: self.runtime.permissions.auto_fallback(&session_id),
                auto_compaction: self.auto_compaction,
                compaction_disabled: settings.compaction_disabled(),
                session_id,
            }
        });
        Ok(agent_profiles::ConversationFork {
            agent,
            config,
            history,
            compaction,
            read_state,
            memory: self
                .directories
                .instructions()
                .and_then(settings::InstructionSettings::active_memory_directory),
            hooks,
            parent_tool_use_id: None,
            skill_model: Some(skill_model),
            skill_shell: self
                .runtime
                .skill_runner
                .as_ref()
                .map(agent_profiles::SkillRunner::skill_shell)
                .unwrap_or_default(),
            usage: self.usage.clone(),
            planning: self.rules.planning(),
            policy,
        })
    }
}
