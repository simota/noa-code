use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::{EndConversation, SessionConfig};
use noa_code_noa::TerminalTab;
use noa_code_tools::PermissionMode;

use crate::agent_profiles::Followups;
use crate::agent_profiles::MainAgentTools;
use crate::background_tasks::Tasks;
use crate::conversation::PreviousConversation;
use crate::launch::arguments::LaunchOptions;
use crate::launch::options::LaunchCli;
use crate::mcp::Connections;
use crate::model_controls::FastPreference;
use crate::output_styles::Styles;
use crate::peer_messaging::AttachedReviews;
use crate::plugin_reload::PluginReload;
use crate::print_input::Stream;
use crate::print_wait::PrintWait;
use crate::prompt_turn::ForegroundDestination;
use crate::providers::Api;
use crate::providers::Backend;
use crate::review::comparison::Workspace;
use crate::runtime::{Runtime, Terminal};
use crate::sdk_hooks::Check;
use crate::sdk_hooks::EndReason;
use crate::sdk_hooks::PromptChecks;
use crate::sdk_hooks::StartSource;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::shell_mode::BackgroundKey;
use crate::shell_mode::process::Received;
use crate::shutdown::Recording;
use crate::side_questions::Threads;
use crate::tui::Task;
use crate::tui::{
    notification_channel::NotificationChannel, permission_notifications::PermissionNotifications,
};
use crate::usage_view::Pricing;
use crate::{
    agent_profiles, background_tasks, config_controls, ide, managed_sessions, model_controls,
    review, settings, side_questions, tool_selection, tui, worktree,
};

pub(in crate::launch) struct TurnLoop<'a, F, W> {
    pub(in crate::launch) options: &'a LaunchOptions,
    pub(in crate::launch) cli: LaunchCli,
    pub(in crate::launch) background: &'a Tasks,
    pub(in crate::launch) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    pub(in crate::launch) stream: &'a mut Option<Stream>,
    pub(in crate::launch) recording: &'a Recording,
    pub(in crate::launch) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(in crate::launch) foreground_destination: &'a mut Option<ForegroundDestination>,
    pub(in crate::launch) mcp_permission_prompt: Option<String>,
    pub(in crate::launch) pricing: Pricing,
    pub(in crate::launch) review_model: Option<String>,
    pub(in crate::launch) tool_selection: tool_selection::Selection,
    pub(in crate::launch) store: Option<managed_sessions::Store>,
    pub(in crate::launch) resume_options: Vec<OsString>,
    pub(in crate::launch) save_next: bool,
    pub(in crate::launch) first_session_id: Option<String>,
    pub(in crate::launch) pending_handoff: Option<String>,
    pub(in crate::launch) cwd: &'a PathBuf,
    pub(in crate::launch) settings: &'a settings::Settings,
    pub(in crate::launch) record_wakeups: bool,
    pub(in crate::launch) launch_directories: Vec<(PathBuf, PathBuf)>,
    pub(in crate::launch) permissions: PermissionMode,
    pub(in crate::launch) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(in crate::launch) diff_workspace: Option<Arc<Workspace>>,
    pub(in crate::launch) skip_deferred_on_resume: bool,
    pub(in crate::launch) plugins: Arc<[noa_code_tools::LocalPlugin]>,
    pub(in crate::launch) agent_catalog: &'a Arc<agent_profiles::Catalog>,
    pub(in crate::launch) task: Option<Task>,
    pub(in crate::launch) bypass_available: bool,
    pub(in crate::launch) _attached_peer_reviews: Option<AttachedReviews>,
    pub(in crate::launch) after_initial_message: Option<Task>,
    pub(in crate::launch) resume_paused_turn: bool,
    pub(in crate::launch) automatic_resume: Option<String>,
    pub(in crate::launch) mcp_dialog: Option<bool>,
    pub(in crate::launch) permission_notifications: &'a Option<Arc<PermissionNotifications>>,
    pub(in crate::launch) notification_channel: NotificationChannel,
    pub(in crate::launch) mcp_connections: &'a Connections,
    pub(in crate::launch) _mcp_startup: tokio::task::JoinSet<()>,
    pub(in crate::launch) ide_session: &'a Option<ide::Session>,
    pub(in crate::launch) directories: &'a DirectorySettings,
    pub(in crate::launch) styles: &'a Styles<'a>,
    pub(in crate::launch) context_files: &'a noa_code_tools::ContextFiles,
    pub(in crate::launch) plugin_reload: &'a PluginReload<'a>,
    pub(in crate::launch) background_shell: bool,
    pub(in crate::launch) mcp_restore: Option<(Option<bool>, NotificationChannel)>,
    pub(in crate::launch) mcp_tasks: noa_code_tools::mcp::TaskMode,
    pub(in crate::launch) mcp_background: Option<(Option<Duration>, noa_code_tools::mcp::TaskMode)>,
    pub(in crate::launch) local_questions: bool,
    pub(in crate::launch) tool_background_key: Option<BackgroundKey>,
    pub(in crate::launch) can_delegate: bool,
    pub(in crate::launch) shell_tool: Option<noa_code_tools::Bash>,
    pub(in crate::launch) config_controls: config_controls::Controls<'a>,
    pub(in crate::launch) model_controls: model_controls::Controls<'a>,
    pub(in crate::launch) carried_turn_fast: Option<FastPreference>,
    pub(in crate::launch) resume_hook_start: Option<tokio::sync::oneshot::Sender<()>>,
    pub(in crate::launch) input_event: Option<(Option<String>, serde_json::Value)>,
    pub(in crate::launch) carried_agents: Vec<background_tasks::agent_handoff::Carried>,
    pub(in crate::launch) carried_shells: BTreeMap<String, Vec<Received>>,
    pub(in crate::launch) sdk_turn_init: bool,
    pub(in crate::launch) _config_changes: W,
    pub(in crate::launch) prompt_checks: PromptChecks<'a>,
    pub(in crate::launch) tab: Option<TerminalTab>,
    pub(in crate::launch) terminal: Terminal,
    pub(in crate::launch) print_wait: PrintWait,
    pub(in crate::launch) terminal_can_suggest: bool,
    pub(in crate::launch) composer: Option<tui::Composer>,
    pub(in crate::launch) routed_prompt_check: Option<Check>,
    pub(in crate::launch) respond_to_bash_commands: bool,
    pub(in crate::launch) api: Api,
    pub(in crate::launch) provider: Backend,
    pub(in crate::launch) subagent_followups: Followups,
    pub(in crate::launch) save_subagents: bool,
    pub(in crate::launch) sdk_agent_tools: MainAgentTools,
    pub(in crate::launch) session_config: SessionConfig,
    pub(in crate::launch) end_conversation: Option<EndConversation>,
    pub(in crate::launch) state: ConversationState,
    pub(in crate::launch) runtime: Runtime,
    pub(in crate::launch) status: ExitCode,
    pub(in crate::launch) pending_findings: Option<String>,
    pub(in crate::launch) side_thread: Threads,
    pub(in crate::launch) _attached_preview: Option<tui::file_preview::attached::Worker>,
    pub(in crate::launch) _attached_diff: Option<review::attached::Worker>,
    pub(in crate::launch) attached_side: Option<side_questions::attached::Worker>,
    pub(in crate::launch) previous: Option<PreviousConversation>,
    pub(in crate::launch) pending_session_start: Option<StartSource>,
    pub(in crate::launch) pending_clear: Option<(&'a str, Option<String>)>,
    pub(in crate::launch) prepare_turn_init: F,
    pub(in crate::launch) schedule_plugin_update: bool,
    pub(in crate::launch) plugin_updates: tokio::task::JoinSet<()>,
}
