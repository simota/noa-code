use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use hook_settings::{HookSettings, PluginHooks, RegisteredSkillHooks};
use noa_code_agent::{InstructionPrompt, SystemPromptOverride, SystemPromptUpdate};
use noa_code_tools::hooks::{PeerSocket, ShellEnvironment};
use session_hooks::{LiveHooks, SessionHooks};

use crate::configured_hooks::{ClientFactory, ConfiguredHook, ModelHookWorkspace};
use crate::model_switch_hooks::{POST_MODEL_SWITCH, PRE_MODEL_SWITCH};
use crate::sdk_hooks::{
    CONFIG_CHANGE, INSTRUCTIONS_LOADED, MESSAGE_DISPLAY, NOTIFICATION, POST_BATCH, PROMPT,
    PROMPT_EXPANSION, STOP, STOP_FAILURE, SUBAGENT_START, SUBAGENT_STOP, TEAMMATE_IDLE, ToolEvent,
};

use super::instructions::InstructionSettings;
use super::local::LocalSettings;

pub(super) use hook_settings::HookLayer;

mod hook_commands;
mod hook_configuration;
mod hook_prompts;
mod hook_queries;
mod hook_settings;
mod lifecycle;
mod notifications;
mod prompt;
mod session_hooks;
pub(super) mod watch;

const TURN_HOOK_EVENTS: &[&str] = &[
    PROMPT,
    PROMPT_EXPANSION,
    MESSAGE_DISPLAY,
    NOTIFICATION,
    CONFIG_CHANGE,
    PRE_MODEL_SWITCH,
    POST_MODEL_SWITCH,
    INSTRUCTIONS_LOADED,
    POST_BATCH,
    STOP,
    STOP_FAILURE,
    SUBAGENT_START,
    SUBAGENT_STOP,
    TEAMMATE_IDLE,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DirectorySource {
    SlashCommand,
    RegisterRepoRoot,
}

impl DirectorySource {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::SlashCommand => "slash_command",
            Self::RegisterRepoRoot => "register_repo_root",
        }
    }
}

#[derive(Clone, Default)]
pub struct DirectorySettings {
    pub local: Option<LocalSettings>,
    hook_settings: Arc<RwLock<Arc<HookSettings>>>,
    live_hooks: Arc<RwLock<LiveHooks>>,
    plugin_hooks: Arc<RwLock<Vec<PluginHooks>>>,
    skill_hooks: Arc<RwLock<Vec<RegisteredSkillHooks>>>,
    trusted_workspace_skill_hooks: bool,
    current: Arc<Mutex<SessionHooks>>,
    sdk_model_switch: Arc<Mutex<Option<crate::sdk_hooks::ModelSwitchCallbacks>>>,
    pub(super) config_files: super::config_changes::Files,
    instructions: Option<InstructionSettings>,
    prompt_options: Option<(Arc<crate::PromptOptions>, Arc<str>)>,
    pub system_update: Arc<RwLock<SystemPromptUpdate>>,
    pub shell_environment: ShellEnvironment,
    mods: Arc<RwLock<Arc<crate::mods::Mods>>>,
}

pub(crate) struct PreparedConversationPrompt {
    base: SystemPromptOverride,
    primary: InstructionPrompt,
    additional: InstructionPrompt,
    snapshot: bool,
}

#[derive(Clone)]
pub(crate) struct ConfiguredToolHook {
    event: ToolEvent,
    pub(crate) matcher: String,
    pub(crate) directory: PathBuf,
    pub(crate) hook: ConfiguredHook,
    pub(crate) label: Arc<str>,
}

impl DirectorySettings {
    pub(crate) fn bind_peer_socket(&self, socket: Arc<PeerSocket>) {
        self.shell_environment.peer_socket().bind(socket.clone());
        self.hook_runtime().bind_peer_socket(socket);
    }

    pub(crate) fn dialog_deadline(&self) -> Option<Duration> {
        self.config_files.dialog_deadline()
    }

    pub(crate) fn configure_command_hooks(
        &self,
        tasks: crate::background_tasks::Tasks,
        stream_events: bool,
        include_hook_events: bool,
        wait_for_startup: bool,
    ) {
        self.hook_runtime().configure_commands(
            tasks,
            stream_events,
            include_hook_events,
            wait_for_startup,
        );
    }
    pub(super) fn with_workspace_hook_trust(trusted: bool) -> Self {
        Self {
            trusted_workspace_skill_hooks: trusted,
            ..Self::default()
        }
    }

    pub(crate) fn configure_model_hooks(
        &self,
        factory: Arc<ClientFactory>,
        spend: crate::usage_view::Spend,
        workspace: ModelHookWorkspace,
    ) {
        self.hook_runtime()
            .configure_model(factory, spend, workspace);
    }

    pub(crate) fn configure_mcp_hooks(
        &self,
        connections: crate::mcp::Connections,
        timeout: Duration,
    ) {
        self.hook_runtime().configure_mcp(connections, timeout);
    }
}

#[cfg(test)]
mod tests;
