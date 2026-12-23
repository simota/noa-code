use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::PathBuf;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use noa_code_agent::{InstructionSources, SessionResume, SessionSource};
use noa_code_tools::PermissionMode;
use serde_json::Value;

use crate::{
    auto_permission, background_sessions, background_tasks, ide, import_config, managed_sessions,
    mcp, model_controls, plugins, print_input, print_output, prompt_suggestions, providers, purge,
    settings, shell_mode, team_panes, tui, usage_view, workspace_move,
};

pub(crate) use arguments::{Arguments, Sideloads};
mod arguments;
#[cfg(test)]
mod tests;

#[derive(Parser)]
#[command(
    name = "noa-code",
    version,
    about = "A coding agent for Noa",
    group(clap::ArgGroup::new("print_launch").args(["print", "init_only"]).multiple(true)),
    args_conflicts_with_subcommands = true,
    subcommand_precedence_over_arg = true
)]
pub(crate) struct Cli {
    /// Print the response and exit. Accepts piped text on standard input.
    #[arg(short, long)]
    pub(crate) print: bool,
    #[arg(long, hide = true, requires = "print", value_parser = clap::value_parser!(i32).range(3..))]
    pub(crate) daemon_schedule_lease: Option<i32>,
    /// Use a scrolling text interface for screen readers.
    #[arg(long, global = true)]
    pub(crate) ax_screen_reader: bool,
    /// Run initialization hooks before a print-mode session
    #[arg(long)]
    pub(crate) init: bool,
    /// Run initialization and session-start hooks, then exit
    #[arg(long, conflicts_with = "background")]
    pub(crate) init_only: bool,
    /// Run maintenance hooks before a print-mode session
    #[arg(long)]
    pub(crate) maintenance: bool,
    /// Enable debug logging with optional category filters
    #[arg(short = 'd', long, global = true, num_args = 0..=1, default_missing_value = "", value_name = "FILTER")]
    pub(crate) debug: Option<String>,
    /// Write debug logs to a specific file
    #[arg(long, global = true, value_name = "PATH")]
    pub(crate) debug_file: Option<PathBuf>,
    /// Include supported Anthropic API beta headers
    #[arg(long, num_args = 1.., value_name = "BETA")]
    pub(crate) betas: Vec<String>,
    #[arg(long, num_args = 1.., value_name = "CHANNEL", hide = true)]
    pub(crate) channels: Vec<mcp::channels::Entry>,
    #[arg(long, num_args = 1.., value_name = "CHANNEL", hide = true)]
    pub(crate) dangerously_load_development_channels: Vec<mcp::channels::Entry>,
    /// Start a background session and print its ID
    #[arg(long = "bg", visible_alias = "background", conflicts_with_all = ["print", "no_session_persistence", "session", "explorer"])]
    pub(crate) background: bool,
    /// Run a shell command in a detached terminal
    #[arg(long = "exec", requires = "background", conflicts_with_all = ["resume", "continue_latest", "fork_session", "worktree"])]
    pub(crate) background_exec: bool,
    #[arg(long, hide = true, requires = "background")]
    pub(crate) agent_view_fast_mode: Option<bool>,
    #[arg(long, hide = true, requires = "background", conflicts_with_all = ["background_exec", "resume", "continue_latest", "fork_session", "task", "task_file"])]
    pub(crate) background_restart_empty: bool,
    #[arg(long, hide = true, num_args = 0..=1, require_equals = true, requires = "background", conflicts_with_all = ["background_exec", "resume", "continue_latest", "fork_session"])]
    pub(crate) agent_view_dispatch: Option<Option<String>>,
    #[arg(skip)]
    pub(crate) agent_view_prompt: Option<String>,
    #[arg(skip)]
    pub(crate) background_input: Option<PathBuf>,
    #[arg(skip)]
    pub(crate) carried_plugin_dirs: bool,
    #[arg(skip)]
    pub(crate) background_new_checkout: bool,
    #[arg(skip)]
    pub(crate) background_id: Option<String>,
    #[arg(skip)]
    pub(crate) background_resume: Option<SessionResume>,
    #[arg(skip)]
    pub(crate) background_shells: Vec<shell_mode::process::Received>,
    #[arg(skip)]
    pub(crate) background_agents: Vec<background_tasks::agent_handoff::Carried>,
    #[arg(skip)]
    pub(crate) background_prompts: Vec<ide::CarriedPrompt>,
    #[arg(skip)]
    pub(crate) background_fast_mode: Option<model_controls::FastModeHandoff>,
    #[arg(skip)]
    pub(crate) background_schedules: Option<Vec<Value>>,
    #[arg(skip)]
    pub(crate) background_git_history: Option<auto_permission::git_amend::SessionCommits>,
    #[arg(skip)]
    pub(crate) background_team: Option<background_tasks::CarriedTeam>,
    #[arg(skip)]
    pub(crate) background_fork: Option<SessionSource>,
    #[arg(skip)]
    pub(crate) resume_launch_options: bool,
    #[arg(skip)]
    pub(crate) resume_from_picker: bool,
    #[arg(long = "visited-transcript", hide = true, global = true)]
    pub(crate) visited_transcripts: Vec<String>,
    #[arg(long, hide = true, global = true)]
    pub(crate) workspace_move_pipe: Option<workspace_move::Handoff>,
    #[arg(long, hide = true, global = true)]
    pub(crate) mcp_task_handoff: Option<i32>,
    #[arg(skip)]
    pub(crate) carried_mcp_tasks: Vec<mcp::tasks::Carried>,
    #[arg(long, hide = true, global = true)]
    pub(crate) worktree_pane_root: Option<PathBuf>,
    #[arg(long, hide = true, global = true, requires = "worktree_pane_root")]
    pub(crate) worktree_pane_binding: Option<String>,
    #[arg(skip)]
    pub(crate) approved_workspace: Option<PathBuf>,
    #[arg(skip)]
    pub(crate) carried_extra_body: Option<serde_json::Map<String, Value>>,
    /// Start with only core file and Bash tools and explicitly supplied extensions.
    #[arg(long, global = true)]
    bare: bool,
    /// Start with custom extensions disabled, retaining managed policy.
    #[arg(long, global = true)]
    safe_mode: bool,
    /// Limit built-in tools, settings sources, and file access for evaluations
    #[arg(long, global = true)]
    restricted: bool,
    /// Stop the run at this estimated API spend in US dollars
    #[arg(long, requires = "print", value_parser = usage_view::parse_budget)]
    pub(crate) max_budget_usd: Option<f64>,
    /// Validate and return a structured answer using a JSON Schema
    #[arg(long, requires = "print")]
    pub(crate) json_schema: Option<String>,
    /// Read plain text or a stream of JSON user messages from standard input
    #[arg(long, value_enum, requires = "print_launch")]
    pub(crate) input_format: Option<print_input::Format>,
    #[arg(long, hide = true)]
    pub(crate) managed_settings: Option<String>,
    #[arg(long, hide = true)]
    pub(crate) await_initialize: bool,
    #[arg(long, hide = true)]
    pub(crate) managed_settings_in_initialize: bool,
    /// Output format for print mode
    #[arg(long, value_enum, requires = "print_launch")]
    pub(crate) output_format: Option<print_output::Format>,
    /// Show full tool input and output, or include conversation events in structured output
    #[arg(long)]
    pub(crate) verbose: bool,
    /// Enable SendUserMessage for direct updates during a turn
    #[arg(long, global = true)]
    pub(crate) brief: bool,
    /// Connect to the IDE on startup when exactly one workspace IDE is available
    #[arg(long, global = true)]
    pub(crate) ide: bool,
    /// Include live text deltas with --output-format stream-json
    #[arg(long, requires = "output_format")]
    pub(crate) include_partial_messages: bool,
    /// Forward subagent text and thinking with --print --output-format stream-json
    #[arg(long)]
    pub(crate) forward_subagent_text: bool,
    /// Emit a predicted next user prompt after a successful stream-json turn
    #[arg(long, num_args = 0..=1, default_missing_value = "true", value_parser = prompt_suggestions::parse_switch)]
    pub(crate) prompt_suggestions: Option<bool>,
    /// Include command hook lifecycle events in the message stream
    #[arg(long)]
    pub(crate) include_hook_events: bool,
    /// Acknowledge streamed user messages on standard output
    #[arg(long, requires = "print")]
    pub(crate) replay_user_messages: bool,
    #[arg(long, hide = true)]
    pub(crate) rewind_files: Option<String>,
    /// Continue the most recent conversation in this working directory
    #[arg(short = 'c', long = "continue", conflicts_with_all = ["resume", "explorer"])]
    pub(crate) continue_latest: bool,
    /// Choose a conversation linked to a pull request number or URL.
    #[arg(long, value_name = "PR", value_parser = background_sessions::links::PullRequestFilter::parse, conflicts_with_all = ["resume", "continue_latest", "background", "explorer"])]
    pub(crate) from_pr: Option<background_sessions::links::PullRequestFilter>,
    /// Use the specified UUID for a new session
    #[arg(long, value_parser = managed_sessions::parse_session_id, conflicts_with_all = ["session", "explorer"])]
    pub(crate) session_id: Option<String>,
    /// Create a separate session when resuming a conversation
    #[arg(long, conflicts_with_all = ["handoff", "explorer"])]
    pub(crate) fork_session: bool,
    /// Set how agent team teammates display (in-process, auto, tmux, or iterm2)
    #[arg(long, value_enum, global = true)]
    pub(crate) teammate_mode: Option<team_panes::Mode>,
    /// Run without saving this conversation
    #[arg(long, requires = "print", conflicts_with = "session")]
    pub(crate) no_session_persistence: bool,
    #[arg(long, hide = true, requires_all = ["restricted", "no_session_persistence"], conflicts_with_all = ["resume", "continue_latest", "background", "explorer"])]
    pub(crate) eval_history: Option<PathBuf>,
    #[arg(long = "eval-mcp-plugin", hide = true, requires_all = ["restricted", "no_session_persistence", "strict_mcp_config"])]
    pub(crate) eval_mcp_plugins: Vec<PathBuf>,
    #[arg(long = "eval-hook-plugin", hide = true, num_args = 2, requires_all = ["restricted", "no_session_persistence", "strict_mcp_config"], conflicts_with_all = ["bare", "safe_mode"])]
    pub(crate) eval_hook_plugins: Vec<PathBuf>,
    #[arg(long = "eval-read-grant", hide = true, requires_all = ["restricted", "no_session_persistence", "strict_mcp_config"])]
    pub(crate) eval_read_grants: Vec<String>,
    #[command(flatten)]
    pub(crate) arguments: Arguments,
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

impl Cli {
    pub(crate) fn launch_mode(&self) -> settings::LaunchMode {
        settings::LaunchMode {
            bare: self.bare
                || std::env::var_os("CLAUDE_CODE_SIMPLE").is_some_and(|value| value == "1"),
            safe: self.safe_mode
                || std::env::var_os("CLAUDE_CODE_SAFE_MODE").is_some_and(|value| value == "1"),
            restricted: self.restricted
                || std::env::var_os("CLAUDE_CODE_RESTRICTED").is_some_and(|value| value == "1"),
            print: self.print || self.init_only,
            ..Default::default()
        }
    }
}

impl Cli {
    pub(crate) fn normalize_debug_argument(&mut self, args: &[OsString]) {
        if let Some(filter) = &mut self.debug
            && !args
                .iter()
                .skip(1)
                .take_while(|arg| *arg != "--")
                .any(|arg| {
                    let raw = arg.as_os_str().as_encoded_bytes();
                    raw.strip_prefix(b"--debug=")
                        .or_else(|| raw.strip_prefix(b"-d="))
                        .is_some_and(|value| value == filter.as_bytes())
                })
        {
            filter.clear();
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum Command {
    #[command(hide = true)]
    TeamModelWorker,
    #[command(hide = true)]
    WorkspaceMoveRelay,
    #[command(hide = true)]
    BashProcessWorker { directory: PathBuf },
    #[command(hide = true)]
    BackgroundSupervisor {
        generation: String,
        #[arg(long)]
        hosted: bool,
        #[arg(long, requires = "hosted")]
        supervisor_log_file: Option<PathBuf>,
        #[arg(long, requires = "hosted")]
        supervisor_configuration_file: Option<PathBuf>,
        #[arg(long, requires = "hosted")]
        supervisor_foreground: bool,
    },
    #[command(hide = true)]
    BackgroundSupervisorHost { generation: String },
    #[command(hide = true)]
    BackgroundWorker {
        id: String,
        generation: String,
        #[arg(long)]
        supervise: bool,
        #[arg(long)]
        fork: bool,
        #[arg(long, alias = "handoff")]
        source_identity: Option<String>,
        #[arg(long)]
        carry_extra_body: bool,
        #[arg(last = true)]
        args: Vec<OsString>,
    },
    /// Monitor and manage background sessions
    Agents {
        /// Show sessions started in this directory
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Print background session status as JSON and exit
        #[arg(long)]
        json: bool,
        /// Include exited sessions in non-interactive listings
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        dispatch: tui::agent_view::Dispatch,
    },
    /// Manage the background session supervisor
    Daemon(background_sessions::daemon::Arguments),
    /// Attach to a background session
    Attach {
        target: String,
        /// Open the session with full tool details
        #[arg(long)]
        verbose: bool,
    },
    /// Show recent output from a background session
    Logs { target: String },
    /// Stop a background session and keep its conversation
    #[command(visible_alias = "kill")]
    Stop { target: String },
    /// Restart a background session using its saved conversation
    Respawn {
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        target: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        trust_project_instructions: bool,
    },
    /// Remove a stopped background session and retain its conversation
    Rm { target: String },
    #[command(hide = true)]
    TeamPane {
        directory: PathBuf,
        member_id: String,
    },
    /// Inspect auto mode classifier rules
    AutoMode {
        #[command(subcommand)]
        command: auto_permission::Command,
    },
    /// Inspect authentication and the selected API provider
    Auth {
        #[command(subcommand)]
        command: providers::auth::Command,
    },
    /// Diagnose installation and configuration
    Doctor,
    /// Import configuration from another coding agent
    Import(import_config::Arguments),
    /// Delete local conversation data for a project
    Purge(purge::Arguments),
    /// Register and inspect MCP servers
    Mcp {
        #[command(subcommand)]
        command: mcp::Command,
    },
    /// Inspect installed and session-only plugins
    #[command(visible_alias = "plugins")]
    Plugin {
        #[command(subcommand)]
        command: plugins::Command,
    },
    /// Run one task to completion, then exit
    Exec(Arguments),
    /// Start an interactive terminal session (default)
    Repl(Arguments),
    /// List saved JSONL sessions, newest first, with their status and last task
    Sessions {
        /// Directory to search; defaults to the current directory
        directory: Option<PathBuf>,
    },
    /// Write a saved session as a readable Markdown transcript
    Export {
        /// The JSONL session file
        session: PathBuf,
        /// Write to a new private file instead of standard output
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
}

pub(crate) fn parse_cli() -> Cli {
    let args: Vec<_> = std::env::args_os().collect();
    let mut cli = parse_cli_args(&args);
    cli.normalize_debug_argument(&args);
    cli
}

fn parse_cli_args(args: &[OsString]) -> Cli {
    let mut command = Cli::command();
    let parsed = command.try_get_matches_from_mut(args);
    if let Ok(matches) = &parsed {
        reject_command_typo(matches);
    }
    if !io::stdout().is_terminal()
        && let [program, flags @ ..] = args
        && flags
            .iter()
            .take_while(|flag| *flag != "--")
            .any(|flag| flag == "--init" || flag == "--maintenance")
        && let Ok(cli) = Cli::try_parse_from(
            [program.clone(), "--print".into()]
                .into_iter()
                .chain(flags.iter().cloned()),
        )
        && (cli.init || cli.maintenance)
    {
        return cli;
    }
    match parsed {
        Ok(matches) => {
            let mut cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
            cli.resume_launch_options = has_resume_launch_options(&command, &matches);
            if cli.command.is_none() && cli.arguments.task.as_deref() == Some("doctor") {
                parse_settings_subcommand().unwrap_or(cli)
            } else {
                cli
            }
        }
        Err(error) => {
            if error.kind() == clap::error::ErrorKind::ArgumentConflict
                && let Some(cli) = parse_settings_subcommand()
            {
                return cli;
            }
            if matches!(
                error.kind(),
                clap::error::ErrorKind::ArgumentConflict | clap::error::ErrorKind::UnknownArgument
            ) && let Ok(matches) = Cli::command()
                .subcommand_precedence_over_arg(false)
                .mut_arg("task", |task| task.num_args(1..))
                .try_get_matches_from(args)
            {
                reject_command_typo(&matches);
            }
            error.exit()
        }
    }
}

fn has_resume_launch_options(command: &clap::Command, matches: &clap::ArgMatches) -> bool {
    command.get_arguments().any(|argument| {
        let id = argument.get_id().as_str();
        matches.value_source(id) == Some(clap::parser::ValueSource::CommandLine)
            && !matches!(
                id,
                "resume"
                    | "from_pr"
                    | "print"
                    | "task"
                    | "cwd"
                    | "plain"
                    | "verbose"
                    | "ax_screen_reader"
                    | "debug"
                    | "debug_file"
            )
    }) || matches.subcommand().is_some_and(|(name, values)| {
        name != "repl"
            || has_resume_launch_options(
                command.find_subcommand(name).expect("matched subcommand"),
                values,
            )
    })
}

fn reject_command_typo(matches: &clap::ArgMatches) {
    const COMMANDS: &[&str] = &[
        "agents",
        "auth",
        "auto-mode",
        "doctor",
        "import",
        "mcp",
        "plugin",
        "plugins",
    ];
    if matches.subcommand_name().is_some()
        || ["print", "background", "continue_latest"]
            .into_iter()
            .any(|flag| matches.get_flag(flag))
        || matches.value_source("resume") == Some(clap::parser::ValueSource::CommandLine)
    {
        return;
    }
    let Some(task) = matches
        .get_many::<String>("task")
        .and_then(|mut tasks| tasks.next())
    else {
        return;
    };
    if !task
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || COMMANDS.contains(&task.as_str())
    {
        return;
    }
    if let Some(command) = COMMANDS
        .iter()
        .find(|command| within_one_command_edit(task.as_bytes(), command.as_bytes()))
    {
        eprintln!("Unknown command {task:?}\nDid you mean noa-code {command}?");
        std::process::exit(1);
    }
}

pub(crate) fn within_one_command_edit(task: &[u8], command: &[u8]) -> bool {
    let common = task
        .iter()
        .zip(command)
        .take_while(|(left, right)| left.eq_ignore_ascii_case(right))
        .count();
    let task = &task[common..];
    let command = &command[common..];
    let same = |left: &[u8], right: &[u8]| left.eq_ignore_ascii_case(right);
    match (task, command) {
        ([], []) => true,
        ([_, tail @ ..], other) if task.len() > command.len() => same(tail, other),
        (other, [_, tail @ ..]) if task.len() < command.len() => same(other, tail),
        ([left, next, tail @ ..], [right, after, rest @ ..])
            if left.eq_ignore_ascii_case(after) && next.eq_ignore_ascii_case(right) =>
        {
            same(tail, rest)
        }
        ([_, tail @ ..], [_, rest @ ..]) => same(tail, rest),
        _ => false,
    }
}

fn parse_settings_subcommand() -> Option<Cli> {
    let matches = Cli::command()
        .args_conflicts_with_subcommands(false)
        .try_get_matches()
        .ok()?;
    let command = matches.subcommand_name()?;
    let plugin_eval = matches
        .subcommand_matches("plugin")
        .and_then(clap::ArgMatches::subcommand_name)
        == Some("eval");
    let options = match command {
        "plugin" => &["plugin_dir", "plugin_url", "trust_project_instructions"][..],
        "auto-mode" => &["bare", "safe_mode", "restricted", "provider"],
        "auth" => &[
            "bare",
            "safe_mode",
            "restricted",
            "provider",
            "trust_project_instructions",
        ],
        "doctor" => &[],
        "import" => &["cwd"],
        "attach" => &["verbose"],
        _ => return None,
    };
    matches
        .ids()
        .filter(|id| {
            matches.value_source(id.as_str()) == Some(clap::parser::ValueSource::CommandLine)
        })
        .all(|id| {
            matches!(id.as_str(), "cwd" | "settings" | "setting_sources")
                || options.contains(&id.as_str())
                || plugin_eval && matches!(id.as_str(), "debug" | "debug_file")
        })
        .then(|| Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit()))
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum PermissionPrompts {
    Host,
    None,
}

pub(crate) fn parse_mode(value: &str) -> Result<PermissionMode, String> {
    match value {
        "read-only" => Ok(PermissionMode::ReadOnly),
        "workspace-write" => Ok(PermissionMode::WorkspaceWrite),
        "full" => Ok(PermissionMode::Full),
        _ => Err("expected read-only, workspace-write or full".into()),
    }
}

fn parse_permission_prompt_tool(value: &str) -> Result<String, &'static str> {
    if value == "stdio"
        || value
            .strip_prefix("mcp__")
            .and_then(|name| name.split_once("__"))
            .is_some_and(|(server, tool)| {
                noa_code_core::valid_mcp_name(server) && noa_code_core::valid_mcp_name(tool)
            })
    {
        Ok(value.to_owned())
    } else {
        Err("expected stdio or a fully qualified MCP tool name (mcp__server__tool)")
    }
}

pub(crate) fn parse_setting_sources(value: Option<&str>) -> Result<InstructionSources, String> {
    let Some(value) = value else {
        return Ok(InstructionSources::ALL);
    };
    let mut sources = InstructionSources::default();
    if !value.is_empty() {
        for source in value.split(',').map(str::trim) {
            match source {
                "user" => sources.user = true,
                "project" => sources.project = true,
                "local" => sources.local = true,
                _ => {
                    return Err(format!(
                        "Error processing --setting-sources: Invalid setting source: {}. Valid options are: user, project, local",
                        tui::safe_text(source)
                    ));
                }
            }
        }
    }
    Ok(sources)
}
