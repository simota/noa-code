use std::path::{Path, PathBuf};
use std::process::ExitCode;

use futures_util::FutureExt;

use crate::cli::Cli;
use crate::plugin_reload::PluginInstall;
use crate::prompt_turn::ForegroundDestination;
use crate::sdk_hooks::EndReason;
use crate::settings::DirectorySettings;
use crate::{background_tasks, plugins, print_input, shutdown, telemetry, worktree};

mod agent_selection;
mod agent_start;
mod arguments;
mod base_tools;
mod command_line;
mod composer_setup;
mod conversation;
mod early_exits;
mod execution_model;
mod file_state;
mod flags;
mod initial_command;
mod initial_prompt;
mod mcp_startup;
mod model_choice;
mod model_finalize;
mod model_setup;
mod options;
mod peer_session;
mod permission_setup;
mod plugin_setup;
mod print_commands;
mod resume_options;
mod resume_selection;
mod sdk_startup;
mod session_commands;
mod session_controls;
mod session_hooks;
mod session_opening;
mod session_prompt;
mod session_records;
mod session_run;
mod session_scope;
mod session_setup;
mod session_target;
mod session_workers;
mod startup_commands;
mod subcommands;
mod terminal_setup;
#[cfg(test)]
mod tests;
mod tool_setup;
mod turns;
mod workspace_settings;
mod worktree_entry;

pub(crate) fn run_cli<'a>(
    cli: Cli,
    managed_dir: &'a Path,
    background: &'a background_tasks::Tasks,
    session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    stream: &'a mut Option<print_input::Stream>,
    hooks: (&'a shutdown::Recording, &'a PluginInstall),
    destination: (
        &'a mut Option<worktree::hooks::Launch>,
        &'a mut Option<ForegroundDestination>,
        &'a mut Vec<plugins::archives::Archive>,
        &'a mut Option<telemetry::Telemetry>,
    ),
) -> futures_util::future::LocalBoxFuture<'a, ExitCode> {
    Box::pin(
        run_cli_inner(
            cli,
            managed_dir,
            background,
            session_end,
            stream,
            hooks,
            destination,
        )
        .map(|exit| exit.unwrap_or_else(|code| code)),
    )
}

async fn run_cli_inner(
    cli: Cli,
    managed_dir: &Path,
    background: &background_tasks::Tasks,
    session_end: &mut Option<(PathBuf, DirectorySettings, EndReason)>,
    stream: &mut Option<print_input::Stream>,
    (recording, plugin_install): (&shutdown::Recording, &PluginInstall),
    (custom_worktree, foreground_destination, plugin_archives, active_telemetry): (
        &mut Option<worktree::hooks::Launch>,
        &mut Option<ForegroundDestination>,
        &mut Vec<plugins::archives::Archive>,
        &mut Option<telemetry::Telemetry>,
    ),
) -> Result<ExitCode, ExitCode> {
    let command_line::CommandLine {
        flags,
        mut cli,
        interactive,
        arguments,
        managed_plugins,
        pricing,
        plugin_dirs,
        checked_mcp,
    } = Box::pin(command_line::read_command_line(
        cli,
        managed_dir,
        background,
        stream,
        plugin_archives,
    ))
    .await?;
    let (options, mut arguments, mut tool_selection) =
        arguments::resolve_arguments(flags, arguments, &cli, interactive, &managed_plugins)?;
    let worktree_settings = worktree_entry::WorktreeSettings {
        options: &options,
        managed_plugins: &managed_plugins,
        plugin_dirs: &plugin_dirs,
    };
    let mut target = Box::pin(session_target::find_session_target(
        &options,
        &mut arguments,
        &mut cli,
        &worktree_settings,
        custom_worktree,
    ))
    .await?;
    let resume_options =
        resume_options::collect_resume_options(&options, &arguments, &cli, &tool_selection)?;
    let mut prompt = Box::pin(initial_prompt::read_initial_prompt(
        &options,
        &mut arguments,
        &cli,
    ))
    .await?;
    let (identity, mut session_output) =
        session_opening::reserve_session(&options, &mut arguments, &cli, &target, background)?;
    let (mut opening, mut start) = Box::pin(session_opening::open_session(
        session_opening::OpeningContext {
            options: &options,
            cli: &mut cli,
            target: &target,
            resume: target.resume.as_deref(),
            identity: &identity,
            session_path: identity.session_path.as_deref(),
            worktree_settings: &worktree_settings,
            background,
            custom_worktree,
        },
    ))
    .await?;
    let mut workspace = Box::pin(workspace_settings::load_workspace_settings(
        workspace_settings::WorkspaceContext {
            options: &options,
            arguments: &mut arguments,
            cli: &mut cli,
            target: &target,
            identity: &identity,
            output: &mut session_output,
            opening: &opening,
            custom_worktree,
            managed_plugins,
        },
    ))
    .await?;
    let scope = session_scope::prepare_session_scope(session_scope::ScopeContext {
        options: &options,
        arguments: &mut arguments,
        cli: &mut cli,
        identity: &identity,
        opening: &opening,
        start: &start,
        settings: &mut workspace.settings,
        tool_selection: &tool_selection,
        custom_worktree,
        background,
    })?;
    let access = permission_setup::configure_permissions(permission_setup::PermissionContext {
        options: &options,
        arguments: &arguments,
        cli: &cli,
        opening: &opening,
        start: &start,
        settings: &mut workspace.settings,
        tool_selection: &tool_selection,
    })?;
    let (protected, mut files) = Box::pin(file_state::prepare_file_state(
        file_state::FileStateContext {
            options: &options,
            cli: &mut cli,
            target: &target,
            identity: &identity,
            opening: &opening,
            start: &start,
            workspace: &workspace,
            access: &access,
            background,
            stream,
            pricing: &pricing,
        },
    ))
    .await?;
    let plugin_setup = Box::pin(plugin_setup::load_plugins(plugin_setup::PluginContext {
        options: &options,
        cli: &cli,
        cwd: &opening.cwd,
        settings: &workspace.settings,
        plugin_dirs: &plugin_dirs,
        plugin_install,
        background,
    }))
    .await?;
    let (catalog, mut agents) = agent_selection::select_agent(agent_selection::AgentContext {
        options: &options,
        arguments: &mut arguments,
        cli: &mut cli,
        opening: &opening,
        settings: &workspace.settings,
        advisor_enabled: workspace.advisor_enabled,
        added_directories: &scope.added_directories,
        plugins: &plugin_setup.plugins,
        tool_selection: &mut tool_selection,
        prompt: &mut prompt,
    })?;
    let startup_model = model_choice::choose_startup_model(model_choice::ModelContext {
        options: &options,
        arguments: &mut arguments,
        cli: &cli,
        identity: &identity,
        opening: &opening,
        start: &start,
        settings: &workspace.settings,
        active_agent: &catalog.active_agent,
        structured_output: &mut session_output.structured_output,
    })?;
    let mut peer_setup = peer_session::start_peers(peer_session::PeerContext {
        options: &options,
        cli: &cli,
        name: &target.name,
        cwd: &opening.cwd,
        start: &start,
        settings: &workspace.settings,
        launch_permissions: access.launch_permissions,
        stream,
    });
    let mut hooks = Box::pin(session_hooks::start_session_hooks(
        session_hooks::HookContext {
            options: &options,
            cli: &mut cli,
            target: &target,
            identity: &identity,
            session_output: &session_output,
            opening: &opening,
            start: &start,
            settings: &workspace.settings,
            tool_selection: &tool_selection,
            catalog: &catalog,
            agents: &agents,
            access: &access,
            startup_model: &startup_model,
            peers: &peer_setup.peers,
            background,
            session_end,
        },
    ))
    .await?;
    let task_start = Box::pin(early_exits::handle_early_exits(
        early_exits::EarlyExitContext {
            options: &options,
            cli: &cli,
            target: &target,
            identity: &identity,
            opening: &opening,
            start: &mut start,
            structured_output: &mut session_output.structured_output,
            settings: &workspace.settings,
            agents: &mut agents,
            permissions_label: access.permissions_label,
            startup_model: &startup_model,
            startup_feedback: &mut hooks.startup_feedback,
            custom_worktree,
            background,
        },
    ))
    .await?;
    let (mcp, mcp_startup) = Box::pin(mcp_startup::start_mcp(mcp_startup::McpContext {
        options: &options,
        cli: &cli,
        cwd: &opening.cwd,
        start: &start,
        settings: &workspace.settings,
        plugins: &plugin_setup.plugins,
        catalog: &catalog,
        agents: &agents,
        checked_mcp,
        peers: peer_setup.peers.take(),
        emit_startup_failures: workspace.emit_startup_failures,
        permissions: access.permissions,
        print_id: &identity.print_id,
        startup_backend: task_start.startup_backend,
        model_diagnostics: &hooks.model_diagnostics,
        structured_output: &mut session_output.structured_output,
        mcp_permission_prompt: &arguments.mcp_permission_prompt,
        tool_selection: &tool_selection,
        background,
        stream,
    }))
    .await?;
    let session_prompt = session_prompt::build_session_prompt(session_prompt::PromptContext {
        options: &options,
        arguments: &mut arguments,
        identity: &identity,
        opening: &opening,
        name: &target.name,
        start: &mut start,
        settings: &mut workspace.settings,
        workspace_approved: workspace.workspace_approved,
        profile: &files.profile,
        profile_memory: agents.profile_memory.take(),
        anthropic_model: startup_model.anthropic_model,
        session_model_selection: &hooks.session_model_selection,
        active_agent: &catalog.active_agent,
        added_directories: &scope.added_directories,
        custom_worktree,
    })?;
    Box::pin(session_run::run_session(session_run::SessionContext {
        options: &options,
        identity: &identity,
        name: &mut target.name,
        workspace: &mut workspace,
        opening: &mut opening,
        access: &access,
        protected: &protected,
        files: &mut files,
        catalog: &catalog,
        peer_setup: &mut peer_setup,
        mcp: &mcp,
        plugin_dirs: &plugin_dirs,
        cli,
        pricing,
        tool_selection,
        arguments,
        store: target.store.take(),
        status_worktree: target.status_worktree.take(),
        resume_options,
        initial_draft: prompt.initial_draft.take(),
        session_output,
        start,
        scope,
        plugin_setup,
        agents,
        startup_model,
        hooks,
        task_start,
        mcp_startup,
        session_prompt,
        background,
        session_end,
        stream,
        recording,
        plugin_install,
        custom_worktree,
        foreground_destination,
        plugin_archives,
        active_telemetry,
    }))
    .await
}
