use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::InstructionSources;
use noa_code_tools::{Approval, ClaudePermissionMode, PermissionMode};

use super::flags::LaunchFlags;
use super::options::LaunchCli;
use crate::approval_dialog::{approve_action, approve_action_tui};
use crate::cli::{Arguments, PermissionPrompts, parse_setting_sources};
use crate::paths::claude_config_dir;
use crate::prompt_options::prompt_text;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::{
    agent_profiles, model_controls, print_output, settings, startup_files, tool_selection, tui,
    worktree,
};

pub(super) struct LaunchOptions {
    pub(super) mode: settings::LaunchMode,
    pub(super) print: bool,
    pub(super) interactive: bool,
    pub(super) setup_trigger: Option<&'static str>,
    pub(super) no_arguments: bool,
    pub(super) format: print_output::Format,
    pub(super) streamed_input: bool,
    pub(super) deny_unanswered_permissions: bool,
    pub(super) permission_host: bool,
    pub(super) hosted_plan_review: bool,
    pub(super) suggest_prompt: bool,
    pub(super) parent_settings: Option<Arc<settings::managed::ParentSettings>>,
    pub(super) automatic_storage: bool,
    pub(super) bare: bool,
    pub(super) safe_mode: bool,
    pub(super) restricted: bool,
    pub(super) move_session: bool,
    pub(super) worktree: Option<Option<String>>,
    pub(super) plain: bool,
    pub(super) setting_sources: Option<String>,
    pub(super) requested_agent: Option<String>,
    pub(super) explicit_settings: Option<(OsString, serde_json::Map<String, serde_json::Value>)>,
    pub(super) mcp_config: Vec<OsString>,
    pub(super) strict_mcp_config: bool,
    pub(super) permission_prompts: Option<PermissionPrompts>,
    pub(super) add_dir: Vec<PathBuf>,
    pub(super) file: Vec<startup_files::Spec>,
    pub(super) trust_project_instructions: bool,
    pub(super) exclude_dynamic_system_prompt_sections: bool,
    pub(super) system_prompt_snapshot: Option<String>,
    pub(super) provider: Option<Backend>,
    pub(super) fallback_model: Option<String>,
    pub(super) requested_effort: Option<String>,
    pub(super) max_thinking_tokens: Option<i64>,
    pub(super) auto_route: bool,
    pub(super) max_turns: Option<usize>,
    pub(super) no_compaction: bool,
    pub(super) usage: bool,
    pub(super) permissions: Option<PermissionMode>,
    pub(super) claude_mode: Option<ClaudePermissionMode>,
    pub(super) dangerously_skip_permissions: bool,
    pub(super) allow_dangerously_skip_permissions: bool,
    pub(super) allowed_tools: Vec<String>,
    pub(super) review: bool,
    pub(super) review_fix: bool,
    pub(super) review_provider: Backend,
    pub(super) explore_provider: Option<Backend>,
    pub(super) explorer: bool,
    pub(super) credential_socket: Option<PathBuf>,
    pub(super) resume_from_permission: Option<String>,
    pub(super) handoff: bool,
    pub(super) slash_commands: bool,
    pub(super) instruction_sources: InstructionSources,
    pub(super) interactive_terminal: bool,
    pub(super) claude_config: Option<PathBuf>,
    pub(super) reader: tui::screen_reader::Preference,
    pub(super) rich: bool,
    pub(super) ask_workspace_trust: bool,
    pub(super) approve: Approval,
}

pub(super) struct LaunchArguments {
    pub(super) flag_betas: Vec<String>,
    pub(super) mcp_permission_prompt: Option<String>,
    pub(super) structured_tool: Option<noa_code_tools::StructuredOutput>,
    pub(super) task: Option<String>,
    pub(super) tmux: Option<worktree::pane::Mode>,
    pub(super) task_file: Option<PathBuf>,
    pub(super) explicit_agents: agent_profiles::Definitions,
    pub(super) cwd: Option<PathBuf>,
    pub(super) approved_directory: Vec<PathBuf>,
    pub(super) system_prompt: Option<String>,
    pub(super) system_prompt_file: Option<PathBuf>,
    pub(super) append_system_prompt: Option<String>,
    pub(super) append_system_prompt_file: Option<PathBuf>,
    pub(super) subagent_appendix: String,
    pub(super) model: Option<String>,
    pub(super) advisor: Option<String>,
    pub(super) thinking: Option<model_controls::LaunchThinking>,
    pub(super) thinking_display: Option<model_controls::LaunchThinkingDisplay>,
    pub(super) autocompact: Option<settings::CompactionWindow>,
    pub(super) review_model: Option<String>,
    pub(super) explore_model: Option<String>,
    pub(super) session_path: Option<PathBuf>,
    pub(super) resume: Option<Option<PathBuf>>,
    pub(super) resume_from_model: Option<String>,
    pub(super) name: Option<String>,
}

pub(super) fn resolve_arguments(
    flags: LaunchFlags,
    arguments: Arguments,
    cli: &LaunchCli,
    interactive: bool,
    managed_plugins: &settings::managed::PluginPolicy,
) -> Result<(LaunchOptions, LaunchArguments, tool_selection::Selection), ExitCode> {
    let LaunchFlags {
        mode,
        print,
        setup_trigger,
        no_arguments,
        flag_betas,
        format,
        streamed_input,
        deny_unanswered_permissions,
        permission_host,
        mcp_permission_prompt,
        hosted_plan_review,
        suggest_prompt,
        parent_settings,
        structured_tool,
        skip_history,
        child_persistence_disabled,
        automatic_storage,
        bare,
        safe_mode,
        restricted,
    } = flags;
    let Arguments {
        move_session,
        task,
        worktree,
        tmux,
        task_file,
        plain,
        disable_slash_commands,
        mut setting_sources,
        agent: requested_agent,
        agents,
        plugin_dir: _,
        plugin_url: _,
        settings: explicit_settings,
        mcp_config,
        strict_mcp_config,
        permission_prompt_tool: _,
        permission_prompts,
        cwd,
        add_dir,
        file,
        approved_directory,
        trust_project_instructions,
        system_prompt,
        system_prompt_file,
        append_system_prompt,
        append_system_prompt_file,
        exclude_dynamic_system_prompt_sections,
        system_prompt_snapshot,
        append_subagent_system_prompt,
        append_subagent_system_prompt_file,
        model,
        advisor,
        mut fallback_model,
        provider,
        effort: requested_effort,
        thinking,
        max_thinking_tokens,
        thinking_display,
        auto_route,
        no_auto_route,
        max_turns,
        autocompact,
        no_compaction,
        usage,
        permissions,
        permission_mode,
        dangerously_skip_permissions,
        allow_dangerously_skip_permissions,
        allowed_tools,
        tool_options,
        review,
        review_fix,
        review_provider,
        review_model,
        explore_provider,
        explore_model,
        explorer,
        credential_socket,
        session: session_path,
        resume,
        resume_from_model,
        resume_from_permission,
        name,
        handoff,
    } = arguments;
    let session_path = session_path.filter(|_| !cli.no_session_persistence);
    let strict_mcp_config = strict_mcp_config || bare || safe_mode;
    let auto_route = !bare
        && !explorer
        && !no_auto_route
        && (auto_route || crate::credentials::api_key("TYPESAFE_API_KEY").is_ok());
    if cli.rewind_files.is_some() {
        if resume.is_none() {
            return Err(fail("--rewind-files requires --resume"));
        }
        if task
            .as_deref()
            .is_some_and(|prompt| !prompt.trim().is_empty())
            || task_file.is_some()
        {
            return Err(fail(
                "--rewind-files is a standalone operation and cannot be used with a prompt",
            ));
        }
        if !print
            || interactive
            || streamed_input
            || worktree.is_some()
            || handoff
            || cli.fork_session
            || session_path.is_some()
            || !file.is_empty()
            || explorer
        {
            return Err(fail(
                "--rewind-files requires a standalone print-mode resume of an existing session",
            ));
        }
    }
    let slash_commands = !disable_slash_commands;
    let subagent_appendix = match prompt_text(
        append_subagent_system_prompt.as_deref(),
        append_subagent_system_prompt_file.as_deref(),
    ) {
        Ok(text) if !interactive => text.unwrap_or_default(),
        Ok(_) => String::new(),
        Err(error) => return Err(fail(&error)),
    };
    let claude_mode = if dangerously_skip_permissions {
        Some(ClaudePermissionMode::BypassPermissions)
    } else {
        permission_mode
    };
    let fallback_model = fallback_model.pop();
    let setting_sources = setting_sources.pop();
    let instruction_sources = match parse_setting_sources(setting_sources.as_deref()) {
        Ok(sources) => mode.setting_sources(sources),
        Err(error) => return Err(fail(&error)),
    };
    let explicit_settings = match explicit_settings
        .last()
        .map(|value| settings::read_override(value))
        .transpose()
    {
        Ok(value) => value,
        Err(error) => return Err(fail(&error)),
    };
    let explicit_agents =
        match agent_profiles::from_flag(agents.as_deref().filter(|_| !safe_mode), interactive) {
            Ok(definitions) => definitions,
            Err(error) => return Err(fail(&error)),
        };
    if streamed_input && (task.is_some() || task_file.is_some() || explorer) {
        return Err(fail(
            "--input-format stream-json reads tasks only from standard input in normal print mode",
        ));
    }
    let tool_selection = match tool_selection::Selection::parse(tool_options) {
        Ok(selection) => selection.with_launch_mode(mode),
        Err(error) => return Err(fail(&error)),
    };
    if cli.session_id.is_some() && (cli.continue_latest || resume.is_some()) && !cli.fork_session {
        return Err(fail(
            "--session-id with --continue or --resume requires --fork-session",
        ));
    }
    if interactive && explorer {
        return Err(fail("explorer mode requires exec"));
    }
    let interactive_terminal = interactive && io::stdin().is_terminal();
    if interactive_terminal && (skip_history || child_persistence_disabled) {
        let reason = if skip_history {
            "CLAUDE_CODE_SKIP_PROMPT_HISTORY is set"
        } else {
            "the parent session disabled persistence"
        };
        eprintln!("Transcript saving is off because {reason}.");
    }
    let claude_config = claude_config_dir();
    let reader = if interactive_terminal && !print && io::stderr().is_terminal() {
        settings::screen_reader_options(
            claude_config
                .as_deref()
                .filter(|_| instruction_sources.user),
            explicit_settings.as_ref().map(|(_, values)| values),
            managed_plugins,
        )
        .start(cli.ax_screen_reader)
    } else {
        tui::screen_reader::Preference::Off
    };
    let rich = interactive && !plain && !tui::screen_reader::enabled() && tui::available();
    let ask_workspace_trust = interactive_terminal
        && !print
        && cli.background_input.is_none()
        && (io::stderr().is_terminal() || io::stdout().is_terminal());
    let approve: Approval = if print {
        |_| false
    } else if rich {
        approve_action_tui
    } else {
        approve_action
    };
    let options = LaunchOptions {
        mode,
        print,
        interactive,
        setup_trigger,
        no_arguments,
        format,
        streamed_input,
        deny_unanswered_permissions,
        permission_host,
        hosted_plan_review,
        suggest_prompt,
        parent_settings,
        automatic_storage,
        bare,
        safe_mode,
        restricted,
        move_session,
        worktree,
        plain,
        setting_sources,
        requested_agent,
        explicit_settings,
        mcp_config,
        strict_mcp_config,
        permission_prompts,
        add_dir,
        file,
        trust_project_instructions,
        exclude_dynamic_system_prompt_sections,
        system_prompt_snapshot,
        provider,
        fallback_model,
        requested_effort,
        max_thinking_tokens,
        auto_route,
        max_turns,
        no_compaction,
        usage,
        permissions,
        claude_mode,
        dangerously_skip_permissions,
        allow_dangerously_skip_permissions,
        allowed_tools,
        review,
        review_fix,
        review_provider,
        explore_provider,
        explorer,
        credential_socket,
        resume_from_permission,
        handoff,
        slash_commands,
        instruction_sources,
        interactive_terminal,
        claude_config,
        reader,
        rich,
        ask_workspace_trust,
        approve,
    };
    let arguments = LaunchArguments {
        flag_betas,
        mcp_permission_prompt,
        structured_tool,
        task,
        tmux,
        task_file,
        explicit_agents,
        cwd,
        approved_directory,
        system_prompt,
        system_prompt_file,
        append_system_prompt,
        append_system_prompt_file,
        subagent_appendix,
        model,
        advisor,
        thinking,
        thinking_display,
        autocompact,
        review_model,
        explore_model,
        session_path,
        resume,
        resume_from_model,
        name,
    };
    Ok((options, arguments, tool_selection))
}
