use std::path::{Path, PathBuf};
use std::process::ExitCode;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::paths::working_directory;
use crate::run_exit::fail;
use crate::{managed_sessions, plugins, settings, tui, worktree};

pub(super) struct WorktreeSettings<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) managed_plugins: &'a settings::managed::PluginPolicy,
    pub(super) plugin_dirs: &'a [PathBuf],
}

impl WorktreeSettings<'_> {
    pub(super) async fn load(
        &self,
        project: &Path,
        mode: settings::LaunchMode,
    ) -> Result<settings::Settings, String> {
        let LaunchOptions {
            ref claude_config,
            instruction_sources,
            ref explicit_settings,
            explorer,
            bare,
            safe_mode,
            trust_project_instructions,
            ..
        } = *self.options;
        let settings = settings::Settings::load_for_launch(
            project,
            claude_config.as_deref(),
            instruction_sources,
            explicit_settings.clone(),
            self.managed_plugins.clone(),
            mode,
        )?;
        if !explorer {
            if !bare && !safe_mode && settings.sync_plugin_install() {
                for error in plugins::Catalog::reconcile_managed_plugins_synchronously(
                    project,
                    claude_config.as_deref(),
                    instruction_sources,
                    &settings,
                    &settings.permissions,
                )
                .await
                .errors
                {
                    eprintln!(
                        "Cannot apply managed plugin configuration: {}",
                        tui::safe_text(&error)
                    );
                }
            }
            let plugins = plugins::Catalog::discover(
                project,
                claude_config.as_deref(),
                instruction_sources,
                self.plugin_dirs,
                &settings,
                &settings.permissions,
                trust_project_instructions,
            );
            settings
                .directories
                .set_plugin_hooks(&plugins.active, project);
        }
        Ok(settings)
    }
}

pub(super) struct WorktreeEntryContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) cwd: &'a Option<PathBuf>,
    pub(super) load_worktree_settings: &'a WorktreeSettings<'a>,
    pub(super) pane_launcher: &'a Option<worktree::pane::Launcher>,
    pub(super) resume: &'a Option<Option<PathBuf>>,
    pub(super) session_path: &'a Option<PathBuf>,
    pub(super) status_worktree: &'a mut Option<tui::StatusWorktree>,
    pub(super) worktree_session_id: &'a mut Option<String>,
}

pub(super) async fn enter_requested_worktree(
    context: WorktreeEntryContext<'_>,
) -> Result<Option<PathBuf>, ExitCode> {
    let WorktreeEntryContext {
        options,
        cli,
        custom_worktree,
        cwd,
        load_worktree_settings,
        pane_launcher,
        resume,
        session_path,
        status_worktree,
        worktree_session_id,
    } = context;
    let LaunchOptions {
        ask_workspace_trust,
        automatic_storage,
        ref claude_config,
        explorer,
        handoff,
        interactive,
        mode,
        print,
        rich,
        ref worktree,
        ..
    } = *options;
    let requested_worktree = if let Some(name) = worktree {
        let result: Result<PathBuf, String> = async {
            if matches!(resume, Some(None)) && !interactive {
                return Err("--resume requires a session ID or name in print mode".into());
            }
            let launch = working_directory(cwd.as_deref()).map_err(|error| error.to_string())?;
            if ask_workspace_trust && !settings::workspace_trusted(&launch, claude_config.as_deref()) {
                return Err(
                    "Open this workspace without --worktree and approve it before creating a worktree."
                        .into(),
                );
            }
            let existing_only = (resume.is_some() || cli.continue_latest)
                && !(cli.background_input.is_some() && cli.fork_session);
            let repository = worktree::Repository::open(&launch);
            let project = repository
                .as_ref()
                .map_or(launch.as_path(), |repo| repo.checkout.as_path());
            let settings = load_worktree_settings.load(
                project,
                settings::LaunchMode {
                    workspace_approved: ask_workspace_trust,
                    workspace_permissions_approved: ask_workspace_trust
                        && settings::workspace_permissions_trusted(&launch, claude_config.as_deref()),
                    ..mode
                },
            )
            .await?;
            if let Some(root) = &cli.worktree_pane_root {
                if let Some(binding) = &cli.worktree_pane_binding {
                    let (binding, id) =
                        worktree::pane::decode_binding(binding).map_err(|error| error.to_string())?;
                    if binding.origin != launch
                        || &binding.root != root
                        || !settings.permissions.permits_context_file(root)
                    {
                        return Err("the worktree hook binding does not match this launch".into());
                    }
                    worktree::hooks::verify_binding(&binding).map_err(|error| error.to_string())?;
                    settings
                        .directories
                        .start_session(session_path.as_deref(), Some(&id), automatic_storage, print)
                        .map_err(|error| error.to_string())?;
                    *custom_worktree = Some(worktree::hooks::Launch::restore(
                        binding,
                        settings.directories,
                    ));
                    *worktree_session_id = Some(id);
                } else {
                    let original = repository.map_err(|error| error.to_string())?;
                    let checkout = worktree::Repository::open(root).map_err(|error| error.to_string())?;
                    let verified = worktree::verify_location(root).map_err(|error| error.to_string())?;
                    if verified.as_ref() != Some(root) || !original.same_repository(&checkout) {
                        return Err("the pane's worktree is no longer a checkout of this repository".into());
                    }
                    if rich {
                        *status_worktree =
                            Some(tui::StatusWorktree::from_launch(root.clone(), launch).await);
                    }
                }
                return Ok(root.clone());
            }
            if !explorer
                && settings
                    .directories
                    .worktree_hooks(worktree::hooks::Event::Create)
                    .next()
                    .is_some()
            {
                let id = cli
                    .session_id
                    .clone()
                    .or_else(|| {
                        resume
                            .as_ref()?
                            .as_deref()
                            .filter(|_| !cli.fork_session && !handoff)
                            .and_then(|target| {
                                managed_sessions::id_from_transcript(target).or_else(|| {
                                    managed_sessions::parse_session_id(target.to_str()?).ok()
                                })
                            })
                    })
                    .map_or_else(managed_sessions::random_session_id, Ok)
                    .map_err(|error| error.to_string())?;
                settings
                    .directories
                    .start_session(session_path.as_deref(), Some(&id), automatic_storage, print)
                    .map_err(|error| error.to_string())?;
                let custom = worktree::hooks::Launch::create(
                    &launch,
                    name.as_deref(),
                    settings.directories,
                    &settings.permissions,
                )
                .await?;
                let root = custom.root().to_owned();
                *custom_worktree = Some(custom);
                *worktree_session_id = Some(id);
                return Ok(root);
            }
            let root = repository
                .map_err(|error| error.to_string())?
                .enter(
                        name.as_deref(),
                        !existing_only && settings.worktree_uses_head(),
                        existing_only,
                        |_, _, _| true,
                )
                .await
                .map_err(|error| error.to_string())?;
            if rich && pane_launcher.is_none() {
                *status_worktree = Some(tui::StatusWorktree::from_launch(root.clone(), launch).await);
            }
            Ok(root)
        }
        .await;
        match result {
            Ok(path) => Some(path),
            Err(error) => return Err(fail(&format!("cannot enter worktree: {error}"))),
        }
    } else {
        None
    };
    Ok(requested_worktree)
}
