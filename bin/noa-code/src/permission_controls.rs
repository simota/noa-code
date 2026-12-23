use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use auto_mode::AutoModeSettings;
use noa_code_agent::SystemPromptUpdate;
use noa_code_tools::{
    ClaudePermissionMode, PermissionMode, PermissionRules, PlanFile, ProtectedPaths,
};

use crate::auto_permission::FallbackSession;
use crate::auto_permission::git_amend::SessionCommits;
use crate::model_switch_hooks::ModelSwitchHooks;
use crate::settings::PermissionFiles;

mod auto_mode;
mod auto_setup;
mod browse;
mod builder;
mod command;
mod denials;
mod dialog;
mod mode;
mod plan;
mod plan_review;
mod prompt;
mod read_approval;
mod read_denials;
mod rows;
mod sandbox;
mod sdk_updates;
mod session_state;
#[cfg(test)]
mod tests;
pub use command::Command;
pub use command::headless_notice;
pub use mode::display_mode_change;

const MODES: [ClaudePermissionMode; 6] = [
    ClaudePermissionMode::Manual,
    ClaudePermissionMode::AcceptEdits,
    ClaudePermissionMode::Plan,
    ClaudePermissionMode::Auto,
    ClaudePermissionMode::DontAsk,
    ClaudePermissionMode::BypassPermissions,
];

#[derive(Clone)]
pub struct Controls {
    rules: Arc<PermissionRules>,
    files: PermissionFiles,
    base: PermissionMode,
    protected: ProtectedPaths,
    initial_name: &'static str,
    bypass_available: bool,
    verification: bool,
    verify_tool: bool,
    update: Arc<RwLock<SystemPromptUpdate>>,
    summary: Arc<[String]>,
    tool_summary: Arc<[String]>,
    plan: Option<Arc<PlanFile>>,
    editable_plan: bool,
    model_switch: Option<Arc<(ModelSwitchHooks, crate::settings::Settings)>>,
    show_context_clear: bool,
    auto_mode: Option<Arc<AutoModeSettings>>,
    auto_fallback: Arc<Mutex<FallbackSession>>,
    git_commits: Arc<Mutex<BTreeMap<String, SessionCommits>>>,
    removal_timeouts: Arc<RwLock<Arc<tokio::sync::Mutex<u8>>>>,
}

impl Controls {
    pub(crate) fn rules(&self) -> &PermissionRules {
        &self.rules
    }

    pub fn new(
        rules: Arc<PermissionRules>,
        base: PermissionMode,
        initial_name: &'static str,
        bypass_available: bool,
        verification: (bool, bool),
        update: Arc<RwLock<SystemPromptUpdate>>,
        summary: Vec<String>,
    ) -> Self {
        let controls = Self {
            rules,
            files: PermissionFiles::default(),
            base,
            protected: ProtectedPaths::default(),
            initial_name,
            bypass_available,
            verification: verification.0,
            verify_tool: verification.1,
            update,
            summary: summary.into(),
            tool_summary: Arc::default(),
            plan: None,
            editable_plan: false,
            model_switch: None,
            show_context_clear: false,
            auto_mode: None,
            auto_fallback: Arc::default(),
            git_commits: Arc::default(),
            removal_timeouts: Arc::default(),
        };
        controls.update_prompt();
        controls
    }

    pub fn name(&self) -> &'static str {
        self.rules
            .active_mode()
            .map_or(self.initial_name, ClaudePermissionMode::name)
    }

    pub fn planning(&self) -> bool {
        self.rules.planning()
    }

    pub fn active_mode(&self) -> Option<ClaudePermissionMode> {
        self.rules.active_mode()
    }
}
