use std::io::{self, IsTerminal};
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_tools::{ClaudePermissionMode, PermissionMode};

use super::arguments::{LaunchArguments, LaunchOptions};
use super::options::LaunchCli;
use super::session_opening::SessionOpening;
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::{settings, tool_selection, tui};

pub(super) struct PermissionSetup {
    pub(super) permission_named_at_launch: bool,
    pub(super) launch_planning: bool,
    pub(super) launch_permissions: PermissionMode,
    pub(super) permissions_label: &'static str,
    pub(super) permissions: PermissionMode,
}

pub(super) struct PermissionContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) arguments: &'a LaunchArguments,
    pub(super) cli: &'a LaunchCli,
    pub(super) opening: &'a SessionOpening,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) settings: &'a mut settings::Settings,
    pub(super) tool_selection: &'a tool_selection::Selection,
}

pub(super) fn configure_permissions(
    context: PermissionContext<'_>,
) -> Result<PermissionSetup, ExitCode> {
    let PermissionContext {
        options,
        arguments,
        cli,
        opening,
        start,
        settings,
        tool_selection,
    } = context;
    let LaunchOptions {
        ref resume_from_permission,
        print,
        hosted_plan_review,
        move_session,
        claude_mode,
        permissions,
        permission_host,
        ref permission_prompts,
        ref allowed_tools,
        interactive_terminal,
        rich,
        dangerously_skip_permissions,
        allow_dangerously_skip_permissions,
        ref claude_config,
        ..
    } = *options;
    let mcp_permission_prompt = &arguments.mcp_permission_prompt;
    let cwd = &opening.cwd;
    let saved_config = opening.original_config.as_ref();
    let saved_permission = saved_config.map(|config| config.permissions.as_str());
    let revisiting_transcript = resume_from_permission.is_some()
        && !cli.visited_transcripts.is_empty()
        && match &start {
            SessionStart::InPlace(saved) => saved.storage_identity().ok(),
            SessionStart::Detached(saved) => saved.storage_identity().ok(),
            _ => None,
        }
        .is_some_and(|identity| cli.visited_transcripts.contains(&identity));
    let can_restore_plan = !cli.fork_session
        && !revisiting_transcript
        && !settings.permissions.prompts_disabled()
        && tool_selection.permits("ExitPlanMode")
        && settings.permissions.permits_tool("ExitPlanMode")
        && (!print
            || hosted_plan_review
                && cli.channels.is_empty()
                && cli.dangerously_load_development_channels.is_empty());
    let saved_permission = if cli.background_input.is_some()
        || move_session
        || saved_permission == Some(PermissionMode::ReadOnly.name())
    {
        saved_permission
    } else if resume_from_permission.as_deref() == Some(PermissionMode::ReadOnly.name()) {
        resume_from_permission.as_deref()
    } else if saved_permission == Some(ClaudePermissionMode::Plan.name()) && can_restore_plan {
        saved_permission
    } else if let Some(current) = resume_from_permission.as_deref() {
        Some(current)
    } else if print || cli.resume_from_picker {
        None
    } else {
        match saved_permission {
            Some("plan" | "bypassPermissions" | "full") => None,
            Some("auto")
                if settings
                    .permissions
                    .validate_mode(ClaudePermissionMode::Auto)
                    .is_err() =>
            {
                None
            }
            Some("default" | "manual") if settings.permissions.configured_mode().is_some() => None,
            saved => saved,
        }
    };
    let claude_mode = if resume_from_permission.is_some() {
        None
    } else {
        claude_mode
    };
    let permission_named_at_launch =
        permissions.is_some() || claude_mode.is_some() || resume_from_permission.is_some();
    let sdk_default_mode = ((permission_host
        || mcp_permission_prompt.is_some()
        || print && permission_prompts.is_some())
        && settings.permissions.configured_mode().is_none()
        && saved_permission.is_none())
    .then_some(ClaudePermissionMode::Manual);
    let launch_planning = permissions.is_none()
        && claude_mode
            .or(sdk_default_mode)
            .or_else(|| settings.permissions.configured_mode())
            == Some(ClaudePermissionMode::Plan);
    let (launch_permissions, permissions_label) = match settings.configure_permissions(
        cwd,
        claude_mode.or(sdk_default_mode),
        permissions,
        saved_permission,
        allowed_tools,
    ) {
        Ok(mode) => mode,
        Err(error) => return Err(fail(&error)),
    };
    if cli.background_input.is_some()
        && settings.permissions.active_mode() == Some(ClaudePermissionMode::BypassPermissions)
        && claude_mode != Some(ClaudePermissionMode::BypassPermissions)
        && !settings.skip_dangerous_mode_permission_prompt_background()
    {
        let _ = settings
            .permissions
            .set_mode(Some(ClaudePermissionMode::Manual));
    }
    if interactive_terminal
        && !print
        && cli.background_input.is_none()
        && io::stdin().is_terminal()
        && io::stderr().is_terminal()
        && settings.permissions.active_mode() == Some(ClaudePermissionMode::BypassPermissions)
        && (dangerously_skip_permissions || claude_mode.is_none())
        && !allow_dangerously_skip_permissions
        && !settings.skip_dangerous_mode_permission_prompt()
    {
        match tui::select_menu_item(
            "WARNING: Bypass Permissions mode skips permission prompts",
            &[("No, exit", true), ("Yes, I accept", true)],
            !rich,
        ) {
            Ok(Some((1, _))) => {
                settings::Settings::save_skip_dangerous_mode_permission_prompt(
                    claude_config.as_deref(),
                );
            }
            Ok(_) => return Err(ExitCode::SUCCESS),
            Err(error) => {
                return Err(fail(&format!(
                    "cannot confirm bypassPermissions mode: {error}"
                )));
            }
        }
    }
    if interactive_terminal
        && !print
        && cli.background_input.is_none()
        && settings.permissions.active_mode() == Some(ClaudePermissionMode::Auto)
        && settings.needs_auto_mode_notice()
    {
        eprintln!(
            "Auto mode is active: a classifier reviews shell commands and risky actions before they run."
        );
        settings::Settings::mark_auto_mode_notice_shown(claude_config.as_deref());
    }
    if !cli.eval_read_grants.is_empty()
        && let Err(error) = Arc::get_mut(&mut settings.permissions)
            .expect("eval permissions are configured before tools")
            .add_eval_read_grants(cwd, &cli.eval_read_grants)
    {
        return Err(fail(error));
    }
    let permissions = if permissions_label.parse::<ClaudePermissionMode>().is_ok() {
        PermissionMode::WorkspaceWrite
    } else {
        launch_permissions
    };
    Ok(PermissionSetup {
        permission_named_at_launch,
        launch_planning,
        launch_permissions,
        permissions_label,
        permissions,
    })
}
