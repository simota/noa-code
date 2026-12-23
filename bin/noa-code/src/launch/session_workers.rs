use std::path::{Path, PathBuf};

use noa_code_agent::SessionJournal;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::agent_profiles::Followups;
use crate::plugin_reload::{PluginReload, run_interactive_plugin_startup};
use crate::{background_tasks, plugins, review, settings, side_questions, tui};

pub(super) struct AttachedWorkers {
    pub(super) _attached_preview: Option<tui::file_preview::attached::Worker>,
    pub(super) _attached_diff: Option<review::attached::Worker>,
    pub(super) attached_side: Option<side_questions::attached::Worker>,
}

pub(super) struct AttachedContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) cwd: &'a PathBuf,
    pub(super) settings: &'a settings::Settings,
    pub(super) diff_workspace: &'a Option<std::sync::Arc<review::comparison::Workspace>>,
    pub(super) subagent_followups: &'a Followups,
    pub(super) journal: &'a SessionJournal,
    pub(super) background: &'a background_tasks::Tasks,
}

pub(super) fn start_attached_workers(context: AttachedContext<'_>) -> AttachedWorkers {
    let AttachedContext {
        options,
        cli,
        cwd,
        settings,
        diff_workspace,
        subagent_followups,
        journal,
        background,
    } = context;
    let slash_commands = options.slash_commands;
    let permission_rules = &settings.permissions;
    let _attached_preview = cli.background_input.as_deref().and_then(|input| {
        match tui::file_preview::attached::Worker::start(
            input,
            cwd.clone(),
            permission_rules.clone(),
        ) {
            Ok(worker) => Some(worker),
            Err(error) => {
                eprintln!("Cannot enable attached file previews: {error}");
                None
            }
        }
    });
    let _attached_diff = cli
        .background_input
        .as_deref()
        .zip(diff_workspace.clone())
        .and_then(|(input, workspace)| {
            match review::attached::Worker::start(input, workspace, permission_rules.clone()) {
                Ok(worker) => Some(worker),
                Err(error) => {
                    eprintln!("Cannot enable the attached diff panel: {error}");
                    None
                }
            }
        });
    let attached_side = cli
        .background_input
        .as_deref()
        .filter(|_| slash_commands)
        .and_then(|input| {
            match side_questions::attached::Worker::start(input, background, subagent_followups) {
                Ok(worker) => Some(worker),
                Err(error) => {
                    eprintln!("Cannot enable attached side questions: {error}");
                    None
                }
            }
        });
    if attached_side.is_some()
        && journal.path().is_some()
        && let Err(error) = subagent_followups.set_storage(journal)
    {
        eprintln!(
            "Cannot list saved subagents: {}",
            tui::safe_text(&error.to_string())
        );
    }
    AttachedWorkers {
        _attached_preview,
        _attached_diff,
        attached_side,
    }
}

pub(super) fn start_plugin_updates(
    options: &LaunchOptions,
    mode: settings::LaunchMode,
    cwd: &Path,
    settings: &settings::Settings,
    plugin_reload: &PluginReload<'_>,
) -> (bool, tokio::task::JoinSet<()>) {
    let LaunchOptions {
        interactive_terminal,
        print,
        explorer,
        streamed_input,
        instruction_sources,
        ref claude_config,
        ..
    } = *options;
    let permission_rules = &settings.permissions;
    let schedule_plugin_update =
        interactive_terminal && !print && !explorer && settings.plugin_auto_updates_enabled();
    if interactive_terminal
        && !print
        && !streamed_input
        && !explorer
        && !mode.bare
        && !mode.safe
        && !mode.restricted
    {
        run_interactive_plugin_startup(
            cwd,
            claude_config.as_deref(),
            instruction_sources,
            permission_rules,
            settings,
        );
    }
    let mut plugin_updates = tokio::task::JoinSet::new();
    if interactive_terminal
        && !print
        && !explorer
        && plugins::Store::new(
            cwd,
            claude_config.as_deref(),
            instruction_sources,
            permission_rules,
        )
        .has_command_plugins(settings)
    {
        plugin_reload.schedule_command_plugin_refresh(&mut plugin_updates);
    }
    (schedule_plugin_update, plugin_updates)
}
