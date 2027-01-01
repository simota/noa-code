use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::SessionConfig;
use noa_code_core::StopReason;
use noa_code_noa::TerminalTab;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::background_tasks::Tasks;
use crate::code_mode::CodeModeState;
use crate::mcp::Connections;
use crate::print_notices::show_company_announcement;
use crate::prompt_loop::update_tab_title;
use crate::providers::Api;
use crate::providers::Backend;
use crate::review::comparison::Workspace;
use crate::run_exit::fail;
use crate::runtime::Terminal;
use crate::session_status::session_model_status;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::{ide, model_controls, permission_controls, settings, setup_wizards, tui};

pub(super) struct ComposerContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) advisor_enabled: bool,
    pub(super) api: &'a Api,
    pub(super) background: &'a Tasks,
    pub(super) cli: &'a LaunchCli,
    pub(super) code_mode_state: &'a CodeModeState,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) diff_workspace: &'a Option<Arc<Workspace>>,
    pub(super) directories: &'a DirectorySettings,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) initial_draft: Option<String>,
    pub(super) launch_directories: &'a Vec<(PathBuf, PathBuf)>,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model_controls: &'a model_controls::Controls<'a>,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) provider: Backend,
    pub(super) session_config: &'a SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) state: &'a ConversationState,
    pub(super) status_worktree: Option<tui::StatusWorktree>,
    pub(super) tab: &'a Option<TerminalTab>,
    pub(super) task: &'a Option<tui::Task>,
    pub(super) terminal: &'a Terminal,
    pub(super) use_routing: bool,
}

pub(super) fn prepare_composer(context: ComposerContext<'_>) -> Result<(), ExitCode> {
    let ComposerContext {
        options,
        advisor_enabled,
        api,
        background,
        cli,
        code_mode_state,
        mut composer,
        context_files,
        cwd,
        diff_workspace,
        directories,
        ide_session,
        mut initial_draft,
        launch_directories,
        mcp_connections,
        model_controls,
        permission_controls,
        provider,
        session_config,
        settings,
        state,
        status_worktree,
        tab,
        task,
        terminal,
        use_routing,
    } = context;
    let LaunchOptions {
        bare,
        interactive_terminal,
        print,
        restricted,
        rich,
        safe_mode,
        slash_commands,
        ..
    } = *options;
    if tab.is_some() {
        update_tab_title(state, settings, None);
    }
    if rich {
        let model = session_model_status(model_controls, provider, session_config);
        if let Some(composer) = &mut composer {
            composer.set_model(model);
            composer.set_permission_controls(permission_controls.clone());
            composer.set_background_tasks(background.clone());
        } else {
            let mut next = tui::Composer::new(
                model.0,
                permission_controls.name(),
                Vec::new(),
                cwd.clone(),
                context_files.clone(),
            )
            .with_slash_commands(slash_commands, advisor_enabled)
            .with_setup_commands(setup_wizards::listed(settings))
            .with_verbose_output(terminal.verbose_output.clone())
            .with_focus_view(settings.focus_view(cli.verbose))
            .with_terminal_renderer(
                settings
                    .interactive_renderer(terminal.model_diagnostics.as_deref(), slash_commands),
            )
            .with_pull_request_links(
                settings,
                !bare && !safe_mode && !restricted && settings.trusted_workspace_gateway,
            )
            .with_fast_cooldown(model.1)
            .with_status_worktree(status_worktree)
            .with_agents_shortcut(settings.left_arrow_opens_agents())
            .with_mcp(mcp_connections.clone())
            .with_ide(ide_session.clone())
            .with_directory_settings(directories.clone())
            .with_file_mentions(launch_directories.clone())
            .with_permission_controls(permission_controls.clone());
            next.set_footer_links(terminal.footer_links.clone());
            next.resume_conversation(state);
            next.set_diff_workspace(diff_workspace.clone());
            if let Some(draft) = initial_draft.take() {
                next.restore_draft(&draft);
            }
            next.set_background_tasks(background.clone());
            if let Err(error) = next.show_session(state, false) {
                return Err(fail(&format!("cannot display startup banner: {error}")));
            }
            *composer = Some(next);
        }
    }
    if let Some(notice) = cli.continue_notice.clone() {
        if let Some(composer) = composer.as_mut().filter(|_| task.is_none()) {
            composer.show_startup_notice(notice);
        } else {
            eprintln!("{notice}");
        }
    }
    if !use_routing && interactive_terminal && !print && cli.background_input.is_none() {
        show_company_announcement(settings, composer.as_mut().filter(|_| task.is_none()));
    }
    if cli.background_input.is_none()
        && (interactive_terminal || print)
        && !api.advisor_availability.pairing_rejected()
        && let Some(notice) = model_controls.advisor_startup_notice(
            (provider, api),
            &session_config.model,
            interactive_terminal && !print,
            slash_commands,
        )
    {
        if let Some(composer) = composer.as_mut().filter(|_| task.is_none()) {
            composer.show_startup_notice(notice);
        } else {
            eprintln!("{notice}");
        }
    }
    if let Some(notice) = code_mode_state.startup_notice()
        && cli.background_input.is_none()
        && (interactive_terminal || print)
    {
        if let Some(composer) = composer.as_mut().filter(|_| task.is_none()) {
            composer.show_startup_notice(notice);
        } else {
            eprintln!("{notice}");
        }
    }
    if let Some(composer) = &mut composer {
        composer.set_code_mode_status(code_mode_state.status_value());
        composer.set_session_color(state);
        if let Err(error) = composer.enable_recap(settings.away_summary_preference().0) {
            eprintln!("Cannot enable automatic session recap: {error}");
        }
        if state.history.1 == Some(StopReason::EndTurn) {
            composer.arm_recap(state, std::time::Instant::now(), || {
                model_controls.clients(provider, api, session_config).0
            });
        }
    }
    Ok(())
}
