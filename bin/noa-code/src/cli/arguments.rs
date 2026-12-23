use std::ffi::OsString;
use std::path::PathBuf;

use clap::Parser;
use noa_code_tools::{ClaudePermissionMode, PermissionMode};

use crate::cli::{PermissionPrompts, parse_mode, parse_permission_prompt_tool};
use crate::providers::Backend;
use crate::{mcp, model_controls, plugins, settings, startup_files, tool_selection, tui, worktree};

#[cfg(test)]
mod tests;

#[derive(Parser)]
pub(crate) struct Arguments {
    #[arg(long, hide = true, requires_all = ["cwd", "resume"])]
    pub(crate) move_session: bool,
    /// The task; omit when --task-file is given
    pub(crate) task: Option<String>,
    /// Start in a worktree by name, #PR number, or GitHub PR or GitLab MR URL.
    #[arg(short = 'w', long, value_name = "NAME", num_args = 0..=1, conflicts_with = "explorer")]
    pub(crate) worktree: Option<Option<String>>,
    /// Create or attach to a terminal session for --worktree
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "auto", value_name = "classic", requires = "worktree")]
    pub(crate) tmux: Option<worktree::pane::Mode>,
    /// Read the task from this file, or from standard input when it is -
    #[arg(long, conflicts_with = "task")]
    pub(crate) task_file: Option<PathBuf>,
    /// Use a line prompt in an interactive session
    #[arg(long)]
    pub(crate) plain: bool,
    /// Disable slash commands and custom skill invocation for this session
    #[arg(long)]
    pub(crate) disable_slash_commands: bool,
    /// Select settings, instruction and skill sources from user,project,local. Pass "" for none.
    #[arg(long, value_name = "SOURCES")]
    pub(crate) setting_sources: Vec<String>,
    /// Run the session as the named agent
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) agent: Option<String>,
    /// Define agents for this session with inline JSON or a JSON file in print mode
    #[arg(long, value_name = "FILE_OR_JSON", conflicts_with = "explorer")]
    pub(crate) agents: Option<OsString>,
    /// Load a plugin directory, folder of plugins, or ZIP for this session
    #[arg(long, value_name = "PATH", conflicts_with = "explorer")]
    pub(crate) plugin_dir: Vec<PathBuf>,
    /// Fetch a plugin ZIP from a URL for this session. Repeat or quote space-separated URLs.
    #[arg(long, value_name = "URL", conflicts_with = "explorer")]
    pub(crate) plugin_url: Vec<String>,
    /// Override Claude model and effort settings with a JSON file or inline object
    #[arg(long, value_name = "FILE_OR_JSON", conflicts_with = "explorer")]
    pub(crate) settings: Vec<OsString>,
    /// Load MCP servers from JSON files or inline JSON
    #[arg(long, value_name = "CONFIGS", num_args = 1.., conflicts_with = "explorer")]
    pub(crate) mcp_config: Vec<OsString>,
    /// Only load MCP servers explicitly supplied with --mcp-config
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) strict_mcp_config: bool,
    /// Route print-mode approvals to an MCP tool or to the structured stream with stdio
    #[arg(long, value_name = "TOOL", value_parser = parse_permission_prompt_tool)]
    pub(crate) permission_prompt_tool: Option<String>,
    /// Choose who answers permission prompts in print mode (default: host)
    #[arg(long, value_enum, value_name = "TARGET")]
    pub(crate) permission_prompts: Option<PermissionPrompts>,
    #[arg(long)]
    pub(crate) cwd: Option<PathBuf>,
    /// Add one or more working directories to this session
    #[arg(long, value_name = "DIRS", num_args = 1..)]
    pub(crate) add_dir: Vec<PathBuf>,
    /// Download files at startup using file_id:relative_path specifications
    #[arg(long, value_name = "SPECS", num_args = 1.., conflicts_with = "explorer")]
    pub(crate) file: Vec<startup_files::Spec>,
    #[arg(long, hide = true)]
    pub(crate) approved_directory: Vec<PathBuf>,
    /// Trust this workspace's project instructions (the saved snapshot on resume)
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) trust_project_instructions: bool,
    /// Replace the default system prompt
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) system_prompt: Option<String>,
    /// Read a replacement system prompt from a UTF-8 file
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) system_prompt_file: Option<PathBuf>,
    /// Append text to the system prompt
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) append_system_prompt: Option<String>,
    /// Read text to append to the system prompt from a UTF-8 file
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) append_system_prompt_file: Option<PathBuf>,
    /// Move workspace-specific instructions and memory into the conversation with the default system prompt
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) exclude_dynamic_system_prompt_sections: bool,
    /// Reuse the saved system prompt until compaction, or rebuild it on each request
    #[arg(long, value_parser = ["on", "off"], conflicts_with = "explorer")]
    pub(crate) system_prompt_snapshot: Option<String>,
    /// Append instructions to every delegated agent's system prompt in print mode
    #[arg(long, conflicts_with_all = ["explorer", "append_subagent_system_prompt_file"])]
    pub(crate) append_subagent_system_prompt: Option<String>,
    /// Read a subagent system prompt appendix from a UTF-8 file
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) append_subagent_system_prompt_file: Option<PathBuf>,
    #[arg(long, value_enum)]
    pub(crate) provider: Option<Backend>,
    #[arg(long)]
    pub(crate) model: Option<String>,
    /// Use an Anthropic server-side advisor model for this session
    #[arg(long, value_name = "MODEL", conflicts_with = "explorer")]
    pub(crate) advisor: Option<String>,
    /// Try these Claude models in order when a model is overloaded or unavailable
    #[arg(long, value_name = "MODELS", conflicts_with = "explorer")]
    pub(crate) fallback_model: Vec<String>,
    #[arg(long, value_parser = settings::LAUNCH_EFFORTS)]
    pub(crate) effort: Option<String>,
    #[arg(long, hide = true)]
    pub(crate) thinking: Option<model_controls::LaunchThinking>,
    #[arg(long, hide = true, allow_negative_numbers = true)]
    pub(crate) max_thinking_tokens: Option<i64>,
    #[arg(long, hide = true)]
    pub(crate) thinking_display: Option<model_controls::LaunchThinkingDisplay>,
    /// Use Jev for the first prompt of a new conversation (default with TYPESAFE_API_KEY)
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) auto_route: bool,
    /// Skip Jev classification and use the normal provider and model settings
    #[arg(long, conflicts_with = "auto_route")]
    pub(crate) no_auto_route: bool,
    /// Maximum model-response rounds per agent run, excluding retries
    #[arg(long)]
    pub(crate) max_turns: Option<usize>,
    /// Set the launch's auto-compact window (auto, 500k, or a token count)
    #[arg(long, conflicts_with = "no_compaction")]
    pub(crate) autocompact: Option<settings::CompactionWindow>,
    /// Disable provider-side conversation compaction
    #[arg(long)]
    pub(crate) no_compaction: bool,
    /// Print per-response input, cache read/write and output token counts to stderr
    #[arg(long)]
    pub(crate) usage: bool,
    #[arg(long, value_parser = parse_mode)]
    pub(crate) permissions: Option<PermissionMode>,
    /// Set the Claude permission mode for this session
    #[arg(long, conflicts_with_all = ["permissions", "dangerously_skip_permissions", "explorer"])]
    pub(crate) permission_mode: Option<ClaudePermissionMode>,
    /// Select bypassPermissions for this session
    #[arg(long, conflicts_with_all = ["permissions", "explorer"])]
    pub(crate) dangerously_skip_permissions: bool,
    /// Allow selecting bypassPermissions during this session
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) allow_dangerously_skip_permissions: bool,
    /// Pre-approve file operations or exact Bash commands without changing the tool list
    #[arg(long = "allowedTools", visible_alias = "allowed-tools", num_args = 1..)]
    pub(crate) allowed_tools: Vec<String>,
    #[command(flatten)]
    pub(crate) tool_options: tool_selection::Options,
    /// Send the diff and verification results to a fresh reviewer context
    #[arg(long)]
    pub(crate) review: bool,
    /// Address review findings and repeat checks up to twice
    #[arg(long, requires = "review")]
    pub(crate) review_fix: bool,
    /// Reviewer provider for --review and the interactive /review command
    #[arg(long, value_enum, default_value = "openai")]
    pub(crate) review_provider: Backend,
    #[arg(long)]
    pub(crate) review_model: Option<String>,
    #[arg(long, value_enum, conflicts_with = "explorer")]
    pub(crate) explore_provider: Option<Backend>,
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) explore_model: Option<String>,
    #[arg(long, hide = true, conflicts_with = "review")]
    pub(crate) explorer: bool,
    #[arg(long, hide = true, requires = "explorer")]
    pub(crate) credential_socket: Option<PathBuf>,
    /// Create a private JSONL history file for this session; with --resume, fork the saved
    /// session into this new file and continue there
    #[arg(long, conflicts_with = "explorer")]
    pub(crate) session: Option<PathBuf>,
    /// Resume by UUID, name, or transcript path. Omit the value to choose a session.
    #[arg(short, long, conflicts_with = "explorer")]
    pub(crate) resume: Option<Option<PathBuf>>,
    #[arg(long, hide = true, requires = "resume")]
    pub(crate) resume_from_model: Option<String>,
    #[arg(long, hide = true, requires = "resume")]
    pub(crate) resume_from_permission: Option<String>,
    /// Set the display name of the current session
    #[arg(short, long, conflicts_with = "explorer")]
    pub(crate) name: Option<String>,
    /// With --resume, continue in a fresh context that starts from a summary of the saved
    /// session instead of its full history; the saved file is left unchanged
    #[arg(long, requires = "resume")]
    pub(crate) handoff: bool,
}

pub(crate) struct Sideloads {
    pub(crate) plugins: Vec<PathBuf>,
    pub(crate) archives: Vec<plugins::archives::Archive>,
    pub(crate) checked_mcp: Option<mcp::ExplicitServers>,
}

impl Arguments {
    pub(crate) async fn prepare_sideloads(
        &self,
        policy: &settings::managed::PluginPolicy,
        environment_plugins: Vec<PathBuf>,
    ) -> Result<Sideloads, String> {
        let checked_mcp = if policy.sideload_flags_disabled() {
            let blocked: Vec<_> = [
                (!self.plugin_dir.is_empty()).then_some("--plugin-dir"),
                (!self.plugin_url.is_empty()).then_some("--plugin-url"),
                self.agents.is_some().then_some("--agents"),
                (!environment_plugins.is_empty()).then_some("CLAUDE_CODE_PLUGIN_DIRS"),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !blocked.is_empty() {
                let unset = if environment_plugins.is_empty() {
                    ""
                } else {
                    ". Unset CLAUDE_CODE_PLUGIN_DIRS before starting noa-code"
                };
                return Err(format!(
                    "{} blocked by managed disableSideloadFlags{unset}",
                    blocked.join(", ")
                ));
            }
            Some(mcp::ExplicitServers::read(&self.mcp_config, true)?)
        } else {
            None
        };
        let mut plugins = Vec::new();
        let mut archives = Vec::new();
        for path in self.plugin_dir.iter().cloned().chain(environment_plugins) {
            if plugins::archives::is_archive(&path) {
                match plugins::archives::unpack(&path) {
                    Ok(archive) => {
                        plugins.push(archive.path().to_owned());
                        archives.push(archive);
                    }
                    Err(error) => eprintln!(
                        "Cannot load local plugin: {}",
                        tui::safe_text(&format!("{}: {error}", path.display()))
                    ),
                }
            } else {
                plugins.push(path);
            }
        }
        for (index, url) in self
            .plugin_url
            .iter()
            .flat_map(|value| value.split_whitespace())
            .enumerate()
        {
            match plugins::archives::fetch(url).await {
                Ok(archive) => {
                    plugins.push(archive.path().to_owned());
                    archives.push(archive);
                }
                Err(error) => eprintln!(
                    "Cannot load plugin URL #{}: {}",
                    index + 1,
                    tui::safe_text(&error)
                ),
            }
        }
        Ok(Sideloads {
            plugins,
            archives,
            checked_mcp,
        })
    }
}
