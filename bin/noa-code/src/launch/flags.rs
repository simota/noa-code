use std::io::{self, BufReader, IsTerminal};
use std::process::ExitCode;
use std::sync::Arc;

use crate::cli::{Cli, PermissionPrompts};
use crate::run_exit::fail;
use crate::{managed_sessions, print_input, print_output, providers, settings};

pub(super) struct LaunchFlags {
    pub(super) mode: settings::LaunchMode,
    pub(super) print: bool,
    pub(super) setup_trigger: Option<&'static str>,
    pub(super) no_arguments: bool,
    pub(super) flag_betas: Vec<String>,
    pub(super) format: print_output::Format,
    pub(super) streamed_input: bool,
    pub(super) deny_unanswered_permissions: bool,
    pub(super) permission_host: bool,
    pub(super) mcp_permission_prompt: Option<String>,
    pub(super) hosted_plan_review: bool,
    pub(super) suggest_prompt: bool,
    pub(super) parent_settings: Option<Arc<settings::managed::ParentSettings>>,
    pub(super) structured_tool: Option<noa_code_tools::StructuredOutput>,
    pub(super) skip_history: bool,
    pub(super) child_persistence_disabled: bool,
    pub(super) automatic_storage: bool,
    pub(super) bare: bool,
    pub(super) safe_mode: bool,
    pub(super) restricted: bool,
}

pub(super) async fn read_launch_flags(
    cli: &mut Cli,
    stream: &mut Option<print_input::Stream>,
) -> Result<LaunchFlags, ExitCode> {
    let mode = cli.launch_mode();
    let print = mode.print;
    let setup_trigger = if cli.init_only || print && cli.init {
        Some("init")
    } else if print && cli.maintenance {
        Some("maintenance")
    } else {
        None
    };
    if cli.init_only {
        cli.no_session_persistence = true;
        cli.continue_latest = false;
        cli.arguments.resume = None;
        cli.fork_session = false;
    }
    let no_arguments = cli.command.is_none() && std::env::args_os().len() == 1;
    let flag_betas = providers::supported_beta_flags(std::mem::take(&mut cli.betas));
    let format = if cli.init_only {
        print_output::Format::Text
    } else {
        cli.output_format.unwrap_or_default()
    };
    let streamed_input =
        !cli.init_only && cli.input_format == Some(print_input::Format::StreamJson);
    if cli.forward_subagent_text && (!print || format != print_output::Format::StreamJson) {
        return Err(fail(
            "--forward-subagent-text requires --print and --output-format=stream-json.",
        ));
    }
    let deny_unanswered_permissions =
        print && cli.arguments.permission_prompts == Some(PermissionPrompts::None);
    let prompt_tool = cli.arguments.permission_prompt_tool.as_deref();
    let permission_host = prompt_tool == Some("stdio") && !deny_unanswered_permissions;
    let mcp_permission_prompt = prompt_tool
        .filter(|tool| print && !deny_unanswered_permissions && *tool != "stdio")
        .map(str::to_owned);
    let hosted_plan_review = print && (permission_host || mcp_permission_prompt.is_some());
    if streamed_input && format != print_output::Format::StreamJson {
        return Err(fail(
            "--input-format stream-json requires --output-format stream-json",
        ));
    }
    if permission_host && !streamed_input {
        return Err(fail(
            "--permission-prompt-tool stdio requires --input-format stream-json",
        ));
    }
    if cli.replay_user_messages && !streamed_input {
        return Err(fail(
            "--replay-user-messages requires --input-format stream-json and --output-format stream-json",
        ));
    }
    if format == print_output::Format::StreamJson && !cli.verbose {
        return Err(fail("--output-format stream-json requires --verbose"));
    }
    let suggest_prompt = cli.prompt_suggestions == Some(true);
    if suggest_prompt && (!print || format != print_output::Format::StreamJson) {
        return Err(fail(
            "--prompt-suggestions requires --print and --output-format=stream-json (prompt_suggestion messages only appear in stream-json output).",
        ));
    }
    if cli.include_partial_messages && format != print_output::Format::StreamJson {
        return Err(fail(
            "--include-partial-messages requires --output-format stream-json",
        ));
    }
    if cli.managed_settings_in_initialize && cli.managed_settings.is_some() {
        return Err(fail(
            "--managed-settings-in-initialize cannot be used with --managed-settings.",
        ));
    }
    if cli.managed_settings_in_initialize
        && (!cli.await_initialize
            || !streamed_input
            || io::stdin().is_terminal()
            || cli.command.is_some())
    {
        return Err(fail(
            "--managed-settings-in-initialize requires --await-initialize and --input-format=stream-json with stdin piped, and cannot be used with a subcommand.",
        ));
    }
    let mut parent_settings = cli
        .managed_settings
        .as_deref()
        .and_then(settings::managed::ParentSettings::from_argument);
    if cli.await_initialize {
        if !streamed_input
            || io::stdin().is_terminal()
            || cli.command.is_some()
            || cli.background_input.is_some()
        {
            return Err(fail(
                "--await-initialize requires --input-format=stream-json with stdin piped and cannot be used with a subcommand.",
            ));
        }
        let mut incoming = match print_input::Stream::spawn(
            BufReader::new(io::stdin()),
            cli.replay_user_messages,
            cli.arguments.resume.is_some() || cli.continue_latest,
        ) {
            Ok(incoming) => incoming,
            Err(error) => {
                return Err(fail(&format!(
                    "cannot start reading standard input: {error}"
                )));
            }
        };
        match incoming
            .await_initialize(cli.managed_settings_in_initialize)
            .await
        {
            Ok(Some(parent)) => {
                if parent.is_some() {
                    parent_settings = parent;
                }
                *stream = Some(incoming);
            }
            Ok(None) => return Err(ExitCode::SUCCESS),
            Err(error) => return Err(fail(&error.to_string())),
        }
    }
    let parent_settings = parent_settings.map(Arc::new);
    let structured_tool = match cli
        .json_schema
        .as_deref()
        .map(noa_code_tools::StructuredOutput::new)
        .transpose()
    {
        Ok(tool) => tool,
        Err(error) => return Err(fail(&error)),
    };
    let skip_history = cli.background_input.is_none() && managed_sessions::skip_prompt_history();
    let child_persistence_disabled =
        cli.background_input.is_none() && !print && managed_sessions::child_persistence_disabled();
    cli.no_session_persistence |= skip_history || child_persistence_disabled;
    let automatic_storage = cli.command.is_none() && !cli.no_session_persistence;
    let settings::LaunchMode {
        bare,
        safe: safe_mode,
        restricted,
        ..
    } = mode;
    Ok(LaunchFlags {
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
    })
}
