use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock, RwLock};

use noa_code_tools::PermissionRules;
use serde_json::{Map, Value};

use crate::api_key_helper::ApiKeyHelper;

mod advisor;
mod agent_features;
mod attribution;
mod auto_mode;
mod caching;
mod compaction;
mod config_changes;
mod context_window;
mod directory;
mod effort;
mod env_allowlist;
mod environment;
mod fast_mode;
mod global_config;
mod instructions;
mod launch;
mod layer_filter;
mod layer_sources;
mod limits;
mod local;
pub(crate) mod managed;
pub(crate) mod memory;
mod model_catalog;
mod model_environment;
mod model_picker;
mod model_policy;
mod model_routing;
mod permission_files;
mod permissions;
mod plugins;
mod preferences;
mod project_options;
mod renderer;
pub(crate) mod sdk;
mod session_model;
mod session_storage;
mod settings_files;
mod shell;
mod spinner_tips;
mod subagent_model;
mod telemetry;
mod terminal_preferences;
mod thinking;
mod workspace_trust;

use advisor::SessionAdvisor;
pub(crate) use auto_mode::{read_personal_auto_mode, reset_personal_auto_mode};
pub(crate) use caching::ModelCaching;
pub use compaction::{AutoCompaction, CompactionWindow};
pub(crate) use config_changes::Files as ConfigFiles;
pub(crate) use context_window::{
    context_model_release, has_extended_context_variant, model_output_cap,
};
pub use directory::DirectorySettings;
pub use directory::DirectorySource;
pub(crate) use directory::watch::Stamp as FileStamp;
pub(crate) use environment::{enabled_switch, process_environment, provider_managed_by_host};
pub(crate) use global_config::{
    default_to_agents_view, disable_bg_stable_path_from_disk, save_default_to_agents_view,
    screen_reader_options,
};
pub use instructions::InstructionSettings;
pub(crate) use launch::LaunchMode;
pub(crate) use layer_sources::inspect_file_layers;
use layer_sources::{SettingsLayer, file_layers};
pub(crate) use local::{
    LocalSettings, effective_uid, lock_personal_file, private_directory, read_object,
    read_personal_file, read_project_object, repair_instruction_file, repair_settings_syntax,
    replace_file_contents, replace_json_array, replace_object, repository_worktree,
    save_status_line, update_project_object, update_settings_file,
    update_settings_file_with_lock_wait,
};
pub(crate) use model_catalog::{
    SMALL_MODEL_PINS, canonical_id, known_anthropic_model_id, pinned_small_model,
    recognized_request_model,
};
pub use model_catalog::{is_opus_plan, model_id};
pub(crate) use model_environment::GatewaySettings;
use model_policy::ModelPolicy;
pub(crate) use model_policy::{model_restriction_message, report_model_restriction};
pub use permission_files::PermissionFiles;
pub(crate) use preferences::GlobalUiPreferences;
use preferences::PersonalTimeSettings;
pub(crate) use preferences::TimeoutPreset;
use renderer::WheelOverride;
pub(crate) use renderer::{
    FocusView, TerminalRenderer, VerboseOutput, VimPreferences, WheelPreferences,
};
use settings_files::object;
pub use settings_files::read_override;
pub(crate) use settings_files::{inline_override, read_file};
pub use shell::DefaultShell;
pub(crate) use spinner_tips::VisibleTip;
use telemetry::TelemetrySettings;
pub(crate) use terminal_preferences::DiffTool;
pub(crate) use workspace_trust::{
    is_home_workspace, remember_workspace_trust, workspace_permission_review,
    workspace_permission_scope, workspace_permissions_trusted, workspace_trust_roots,
    workspace_trusted,
};

const ENABLE_SDK_CHECKPOINTS: &str = "CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING";
const DISABLE_FILE_CHECKPOINTS: &str = "CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING";
const FILE_CHECKPOINTING: &str = "fileCheckpointingEnabled";
const RESPOND_TO_BASH_COMMANDS: &str = "respondToBashCommands";
const RESPONSE_LANGUAGE: &str = "language";
const COMPANY_ANNOUNCEMENTS: &str = "companyAnnouncements";
const PERFORCE_MODE: &str = "CLAUDE_CODE_PERFORCE_MODE";
const GLOB_HIDDEN: &str = "CLAUDE_CODE_GLOB_HIDDEN";
const GLOB_TIMEOUT_SECONDS: &str = "CLAUDE_CODE_GLOB_TIMEOUT_SECONDS";
const USE_BUILTIN_RIPGREP: &str = "USE_BUILTIN_RIPGREP";
const DISABLE_BG_SHELL_PRESSURE_REAP: &str = "CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP";
const BASH_MAX_OUTPUT_LENGTH: &str = "BASH_MAX_OUTPUT_LENGTH";
const BASH_OUTPUT_MAX_CHARS: &str = "bashOutputMaxChars";
const MAINTAIN_PROJECT_WORKING_DIR: &str = "CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR";
const CLAUDE_CODE_SHELL: &str = "CLAUDE_CODE_SHELL";
const CLAUDE_CODE_SHELL_PREFIX: &str = "CLAUDE_CODE_SHELL_PREFIX";
const DISABLE_SHELL_HEAD_START: &str = "CLAUDE_CODE_DISABLE_SHELL_HEAD_START";
const CLAUDE_CODE_SUBPROCESS_ENV_SCRUB: &str = "CLAUDE_CODE_SUBPROCESS_ENV_SCRUB";
const CLAUDE_CODE_SCRIPT_CAPS: &str = "CLAUDE_CODE_SCRIPT_CAPS";
const CLAUDE_CODE_BASH_EDIT_DIFF: &str = "CLAUDE_CODE_BASH_EDIT_DIFF";
const BASH_EDIT_DIFF_ENABLED: &str = "bashEditDiffEnabled";
const CLAUDE_CODE_PROCESS_WRAPPER: &str = "CLAUDE_CODE_PROCESS_WRAPPER";
const CLAUDE_CODE_TOOL_MEMORY_LIMIT: &str = "CLAUDE_CODE_TOOL_MEMORY_LIMIT";
const CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE: &str = "CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE";
const USE_POWERSHELL_TOOL: &str = "CLAUDE_CODE_USE_POWERSHELL_TOOL";
const DEFAULT_SHELL: &str = "defaultShell";
const CLAUDE_CODE_TMPDIR: &str = "CLAUDE_CODE_TMPDIR";
const DISABLE_FILE_MENTIONS: &str = "CLAUDE_CODE_DISABLE_FILE_MENTIONS";
const DISABLE_ATTACHMENTS: &str = "CLAUDE_CODE_DISABLE_ATTACHMENTS";
const TIME_ZONE: &str = "timeZone";
const SYNTAX_HIGHLIGHTING_DISABLED: &str = "syntaxHighlightingDisabled";
const EMOJI_COMPLETION_ENABLED: &str = "emojiCompletionEnabled";
const DISABLE_INSTRUCTION_FILES: &str = "CLAUDE_CODE_DISABLE_CLAUDE_MDS";
const DISABLE_GIT_INSTRUCTIONS: &str = "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS";
pub(crate) const CUSTOM_MODEL_OPTION: &str = "ANTHROPIC_CUSTOM_MODEL_OPTION";
pub(crate) const CUSTOM_MODEL_NAME: &str = "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME";
pub(crate) const CUSTOM_MODEL_DESCRIPTION: &str = "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION";
const MODEL_CAPABILITY_ENV: &[&str] = &[
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    CUSTOM_MODEL_OPTION,
];

pub(crate) const MAX_BYTES: usize = 2 * 1024 * 1024;
const AUTO_MODE_SETUP_OFFER_DISMISSED: &str = "autoModeSetupOfferDismissed";
const SUBAGENT_DEPTH: &str = "CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH";
const SYNC_PLUGIN_INSTALL: &str = "CLAUDE_CODE_SYNC_PLUGIN_INSTALL";
const SYNC_PLUGIN_INSTALL_TIMEOUT: &str = "CLAUDE_CODE_SYNC_PLUGIN_INSTALL_TIMEOUT_MS";
const ENABLE_BACKGROUND_PLUGIN_REFRESH: &str = "CLAUDE_CODE_ENABLE_BACKGROUND_PLUGIN_REFRESH";
const DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL: &str =
    "CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL";
const SUBAGENT_MODEL: &str = "CLAUDE_CODE_SUBAGENT_MODEL";
const SUBAGENT_MODEL_FORCE: &str = "CLAUDE_CODE_SUBAGENT_MODEL_FORCE";
const SUBAGENT_EFFORT: &str = "CLAUDE_CODE_SUBAGENT_EFFORT";
const DISABLE_BACKGROUND_TASKS: &str = "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS";
pub(crate) const DISABLE_PERMISSION_PROMPT_NOTIFY_HOOKS: &str =
    "CLAUDE_CODE_DISABLE_PERMISSION_PROMPT_NOTIFY_HOOKS";
const DISABLE_TERMINAL_TITLE: &str = "CLAUDE_CODE_DISABLE_TERMINAL_TITLE";
const DISABLE_REFUSAL_FALLBACK: &str = "CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK";
const SWITCH_MODELS_ON_FLAG: &str = "switchModelsOnFlag";
const TERMINAL_TITLE_FROM_RENAME: &str = "terminalTitleFromRename";
pub(crate) const TERMINAL_PROGRESS_BAR: &str = "terminalProgressBarEnabled";
pub(crate) const REDUCED_MOTION: &str = "prefersReducedMotion";
pub(crate) const SHOW_TIPS: &str = "spinnerTipsEnabled";
pub(crate) const RESPECT_GITIGNORE: &str = "respectGitignore";
pub(crate) const SHOW_TURN_DURATION: &str = "showTurnDuration";
pub(crate) const PR_STATUS_FOOTER_ENABLED: &str = "prStatusFooterEnabled";
const SPINNER_VERBS: &str = "spinnerVerbs";
pub(crate) const AWAY_SUMMARY_ENABLED: &str = "awaySummaryEnabled";
pub(crate) const PROMPT_SUGGESTION_ENABLED: &str = "promptSuggestionEnabled";
pub(crate) const ENABLE_AWAY_SUMMARY: &str = "CLAUDE_CODE_ENABLE_AWAY_SUMMARY";
pub(crate) const QUESTION_TIMEOUT: &str = "askUserQuestionTimeout";
pub(crate) const DIALOG_EXPIRY: &str = "dialogExpiry";
pub(crate) const CROSS_SESSION_INBOUND: &str = "crossSessionInbound";
const FORK_SUBAGENT: &str = "CLAUDE_CODE_FORK_SUBAGENT";
const EXPERIMENTAL_AGENT_TEAMS: &str = "CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS";
const PRINT_BG_WAIT_CEILING_MS: &str = "CLAUDE_CODE_PRINT_BG_WAIT_CEILING_MS";
const RESUME_INTERRUPTED_TURN: &str = "CLAUDE_CODE_RESUME_INTERRUPTED_TURN";
const RESUME_INTERRUPTED_TURN_MAX_AGE_MS: &str = "CLAUDE_CODE_RESUME_INTERRUPTED_TURN_MAX_AGE_MS";
const RESUME_PROMPT: &str = "CLAUDE_CODE_RESUME_PROMPT";
const DISABLE_CRON: &str = "CLAUDE_CODE_DISABLE_CRON";
const LOOP_KEEPALIVE: &str = "CLAUDE_CODE_LOOP_KEEPALIVE";
const DISABLE_BUNDLED_SKILLS: &str = "CLAUDE_CODE_DISABLE_BUNDLED_SKILLS";
const DISABLE_WEB_FETCH: &str = "CLAUDE_CODE_DISABLE_WEB_FETCH";
const WEB_FETCH_DEADLINE_MS: &str = "CLAUDE_CODE_WEBFETCH_DEADLINE_MS";
const WEB_FETCH_CACHE_TTL_MS: &str = "CLAUDE_CODE_WEBFETCH_CACHE_TTL_MS";
const WEB_FETCH_SILENCE_MS: &str = "CLAUDE_CODE_WEBFETCH_SILENCE_MS";
pub(crate) const WEB_TOOL_ENVIRONMENT: &[&str] = &[
    DISABLE_WEB_FETCH,
    WEB_FETCH_DEADLINE_MS,
    WEB_FETCH_CACHE_TTL_MS,
    WEB_FETCH_SILENCE_MS,
    crate::web_tools::SEARCH_CAP_ENV,
    crate::web_tools::SEARCH_REFILL_ENV,
];
const MAX_CONCURRENT_SUBAGENTS: &str = "CLAUDE_CODE_MAX_CONCURRENT_SUBAGENTS";
const DISABLE_COST_WARNINGS: &str = "DISABLE_COST_WARNINGS";
const DISABLE_LEGACY_MODEL_REMAP: &str = "CLAUDE_CODE_DISABLE_LEGACY_MODEL_REMAP";
const MAX_STRUCTURED_OUTPUT_RETRIES: &str = "MAX_STRUCTURED_OUTPUT_RETRIES";
pub(crate) const DEFAULT_STRUCTURED_OUTPUT_ATTEMPTS: usize = 5;
const MAX_TURNS_ENV: &str = "CLAUDE_CODE_MAX_TURNS";
const SIMPLE_SYSTEM_PROMPT_ENV: &str = "CLAUDE_CODE_SIMPLE_SYSTEM_PROMPT";
const DISABLE_INSTALLATION_CHECKS_ENV: &str = "DISABLE_INSTALLATION_CHECKS";
pub(crate) const ISOLATE_PEER_MACHINES: &str = "isolatePeerMachines";
pub(crate) const SKIP_AUTO_PERMISSION_PROMPT: &str = "skipAutoPermissionPrompt";
pub(crate) const SKIP_DANGEROUS_MODE_PERMISSION_PROMPT: &str = "skipDangerousModePermissionPrompt";
pub(crate) const AUTO_CONNECT_IDE: &str = "autoConnectIde";
pub(crate) const AUTO_CONNECT_IDE_ENV: &str = "CLAUDE_CODE_AUTO_CONNECT_IDE";
pub(crate) const AUTO_INSTALL_IDE_EXTENSION: &str = "autoInstallIdeExtension";
pub(crate) const IDE_SKIP_AUTO_INSTALL_ENV: &str = "CLAUDE_CODE_IDE_SKIP_AUTO_INSTALL";
pub(crate) const IDE_HOST_OVERRIDE_ENV: &str = "CLAUDE_CODE_IDE_HOST_OVERRIDE";
pub(crate) const IDE_SKIP_VALID_CHECK_ENV: &str = "CLAUDE_CODE_IDE_SKIP_VALID_CHECK";
pub(crate) const CONFIG_LOCK_WAIT_MS_ENV: &str = "CLAUDE_CODE_CONFIG_LOCK_WAIT_MS";
pub(crate) const EMIT_SESSION_STATE_EVENTS_ENV: &str = "CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS";
pub(crate) const STARTUP_FAILURE_RESULTS_ENV: &str = "CLAUDE_CODE_STARTUP_FAILURE_RESULTS";
pub(crate) const EXIT_AFTER_STOP_DELAY_ENV: &str = "CLAUDE_CODE_EXIT_AFTER_STOP_DELAY";
pub(crate) const BG_TASKS_REPORT_RUNNING_ENV: &str = "CLAUDE_CODE_BG_TASKS_REPORT_RUNNING";
pub(crate) const DISABLE_BG_EXIT_HANDOFF_ENV: &str = "CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF";
pub(crate) const DISABLE_BG_STABLE_PATH_ENV: &str = "CLAUDE_CODE_DISABLE_BG_STABLE_PATH";
pub(crate) const DISABLE_AGENT_PROGRESS_SUMMARIES_ENV: &str =
    "CLAUDE_CODE_DISABLE_AGENT_PROGRESS_SUMMARIES";
pub(crate) const DISABLE_EXPLORE_PLAN_AGENTS_ENV: &str = "CLAUDE_CODE_DISABLE_EXPLORE_PLAN_AGENTS";
pub(crate) const SUBAGENT_HISTORY_ENV: &str = "CLAUDE_CODE_SUBAGENT_HISTORY";
pub(crate) const WORKER_CHECKIN_SCHEDULE_ENV: &str = "CLAUDE_CODE_WORKER_CHECKIN_SCHEDULE";
const EFFORT_LEVEL: &str = "CLAUDE_CODE_EFFORT_LEVEL";
const DISABLE_ULTRATHINK: &str = "CLAUDE_CODE_DISABLE_ULTRATHINK";
const DISABLE_WORKFLOWS_ENV: &str = "CLAUDE_CODE_DISABLE_WORKFLOWS";
const DISABLE_WORKFLOWS: &str = "disableWorkflows";
const ENABLE_WORKFLOWS: &str = "enableWorkflows";
const MAX_THINKING_TOKENS: &str = "MAX_THINKING_TOKENS";
const DISABLE_THINKING: &str = "CLAUDE_CODE_DISABLE_THINKING";
const DISABLE_ADAPTIVE_THINKING: &str = "CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING";
const THINKING_ENABLED: &str = "alwaysThinkingEnabled";
const SHOW_THINKING_SUMMARIES: &str = "showThinkingSummaries";
const AUTO_COMPACT_WINDOW: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
const AUTO_COMPACT_PERCENT: &str = "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE";
const DISABLE_AUTO_COMPACT: &str = "DISABLE_AUTO_COMPACT";
const DISABLE_COMPACT: &str = "DISABLE_COMPACT";
const AUTO_COMPACT_ENABLED: &str = "autoCompactEnabled";
pub(crate) const USE_AUTO_MODE_DURING_PLAN: &str = "useAutoModeDuringPlan";
pub(crate) const DEFAULT_TO_AGENTS_VIEW: &str = "defaultToAgentsView";
const DISABLE_AGENT_VIEW: &str = "disableAgentView";
const DISABLE_AGENT_VIEW_ENV: &str = "CLAUDE_CODE_DISABLE_AGENT_VIEW";
const NEW_INIT_ENV: &str = "CLAUDE_CODE_NEW_INIT";
const IDLE_COMPACTION: &str = "idleCompaction";
const IDLE_COMPACT_MIN_TOKENS: &str = "CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS";
const PROMPT_CACHE_TTL: &str = "promptCacheTtl";
const SUBAGENT_CACHE_TTL: &str = "subagentPromptCacheTtl";
const PROMPT_CACHE_TTL_ENV: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";
const SUBAGENT_CACHE_TTL_ENV: &str = "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL";
const DISABLE_PROMPT_CACHING: &str = "DISABLE_PROMPT_CACHING";
const FORCE_FIVE_MINUTE_CACHE: &str = "FORCE_PROMPT_CACHING_5M";
const ENABLE_HOUR_CACHE: &str = "ENABLE_PROMPT_CACHING_1H";
const ENABLE_HOUR_CACHE_BEDROCK: &str = "ENABLE_PROMPT_CACHING_1H_BEDROCK";
const DISABLE_EXTENDED_CONTEXT: &str = "CLAUDE_CODE_DISABLE_1M_CONTEXT";
const MAX_CONTEXT_TOKENS: &str = "CLAUDE_CODE_MAX_CONTEXT_TOKENS";
const MAX_OUTPUT_TOKENS: &str = "CLAUDE_CODE_MAX_OUTPUT_TOKENS";
const DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT: &str =
    "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT";
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub const LAUNCH_EFFORTS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultracode"];

#[derive(Clone, Default)]
pub struct Settings {
    layers: Vec<Map<String, Value>>,
    legacy_notification_channel: Option<String>,
    legacy_terminal_progress: Option<bool>,
    legacy_verbose: Option<bool>,
    legacy_diff_tool: Option<DiffTool>,
    legacy_focus: bool,
    focus_config: Option<PathBuf>,
    renderer_config: Option<PathBuf>,
    personal_notification_channel: Arc<RwLock<Option<String>>>,
    personal_diff_tool: Arc<RwLock<Option<DiffTool>>>,
    flag_settings: Option<config_changes::FlagLayer>,
    trusted_workspace_hooks: bool,
    model_policy: Arc<ModelPolicy>,
    model_overrides: BTreeMap<String, String>,
    model_environment_sources: Option<Arc<model_environment::Sources>>,
    workspace_model_layers: std::ops::Range<usize>,
    pub(crate) project_screen_reader_requested: bool,
    api_key_helpers: Vec<(bool, Option<Arc<ApiKeyHelper>>)>,
    custom_headers_helper: Option<Arc<crate::custom_headers_helper::CustomHeadersHelper>>,
    pub(crate) gateway_directory: PathBuf,
    pub(crate) trusted_workspace_gateway: bool,
    pub(crate) carried_extra_body: Option<Map<String, Value>>,
    pub(crate) flag_betas: Vec<String>,
    pub(crate) flag_advisor_model: Option<String>,
    session_advisor: Arc<RwLock<SessionAdvisor>>,
    mode: LaunchMode,
    pub permissions: Arc<PermissionRules>,
    pub permission_files: PermissionFiles,
    pub permission_rules_summary: Vec<String>,
    pub directories: DirectorySettings,
    pub mcp: crate::mcp::ServerSettings,
    pub(crate) managed_plugins: managed::PluginPolicy,
    additional_instructions: bool,
    subagent_depth: Option<usize>,
    pub agent_from_workspace: bool,
    personal_layer: Option<usize>,
    pub(crate) flag_fast_mode: Option<bool>,
    flag_auto_mode: Option<Value>,
    personal_auto_mode: Arc<RwLock<Option<Value>>>,
    personal_setup_offer_dismissed: Arc<AtomicBool>,
    personal_auto_compact: Arc<RwLock<Option<bool>>>,
    personal_plan_auto_mode: Arc<RwLock<Option<bool>>>,
    personal_idle_compaction: Arc<RwLock<Option<bool>>>,
    personal_thinking: Arc<RwLock<Option<bool>>>,
    personal_terminal_progress: Arc<RwLock<Option<bool>>>,
    personal_reduced_motion: Arc<RwLock<Option<bool>>>,
    personal_show_tips: Arc<RwLock<Option<bool>>>,
    personal_time: Arc<RwLock<PersonalTimeSettings>>,
    spinner_tips: Arc<OnceLock<spinner_tips::Catalog>>,
    personal_verbose: Arc<RwLock<Option<bool>>>,
    personal_auto_scroll: Arc<RwLock<Option<bool>>>,
    global_ui: Arc<GlobalUiPreferences>,
    wheel_override: Arc<RwLock<WheelOverride>>,
    personal_away_summary: Arc<RwLock<Option<bool>>>,
    personal_prompt_suggestion: Arc<RwLock<Option<bool>>>,
    personal_question_timeout: Arc<RwLock<Option<TimeoutPreset>>>,
    personal_vim: Arc<RwLock<Option<bool>>>,
    monitor_network_environment: BTreeMap<String, String>,
    process_wrapper: Option<Box<(Option<String>, Option<String>)>>,
    invalid_settings: bool,
    plugin_layers: Vec<(bool, Map<String, Value>)>,
    marketplace_layers: Vec<(bool, BTreeMap<String, bool>)>,
    plugin_configs: BTreeMap<String, Map<String, Value>>,
    telemetry: Option<Box<TelemetrySettings>>,
    version_policy: crate::updates::VersionPolicy,
    isolate_peer_machines: bool,
    skip_auto_permission_prompt: bool,
    auto_mode_notice_shown: bool,
    skip_dangerous_mode_permission_prompt: bool,
    skip_dangerous_mode_permission_prompt_background: bool,
    disable_bg_stable_path: bool,
    auto_connect_ide: Option<bool>,
    auto_install_ide_extension: Option<bool>,
    global_workflow_size_guideline: Option<crate::workflows::SizeGuideline>,
    code_mode_sources: crate::code_mode::CodeModeEnvSources,
}

const SCROLL_SPEED: &str = "CLAUDE_CODE_SCROLL_SPEED";
pub(crate) const EXTERNAL_EDITOR_CONTEXT: &str = "externalEditorContext";
pub(crate) const EDITOR_MODE: &str = "editorMode";
const VIM_INSERT_REMAPS: &str = "vimInsertModeRemaps";

#[cfg(test)]
mod tests;
