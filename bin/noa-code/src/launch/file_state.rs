use std::io::{self, BufReader, Read};
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_tools::{PermissionMode, ProtectedPaths};

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use super::permission_setup::PermissionSetup;
use super::session_opening::{SessionIdentity, SessionOpening};
use super::session_target::SessionTarget;
use super::workspace_settings::WorkspaceSettings;
use crate::providers::Backend;
use crate::run_exit::{fail, fail_startup};
use crate::session_start::SessionStart;
use crate::usage_view::Pricing;
use crate::{
    background_sessions, background_tasks, managed_sessions, print_input, profile, review,
    settings, startup_files, tui,
};

pub(super) struct FileState {
    pub(super) startup_deferred: bool,
    pub(super) skip_deferred_on_resume: bool,
    pub(super) file_rewind: Option<print_input::FileRewind>,
    pub(super) checkpoints: Option<noa_code_tools::checkpoints::FileCheckpoints>,
    pub(super) diff_workspace: Option<Arc<review::comparison::Workspace>>,
    pub(super) profile: Option<profile::Profile>,
}

pub(super) struct FileStateContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) target: &'a SessionTarget,
    pub(super) identity: &'a SessionIdentity,
    pub(super) opening: &'a SessionOpening,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) workspace: &'a WorkspaceSettings,
    pub(super) access: &'a PermissionSetup,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) pricing: &'a Pricing,
}

pub(super) async fn prepare_file_state(
    context: FileStateContext<'_>,
) -> Result<(ProtectedPaths, FileState), ExitCode> {
    let FileStateContext {
        options,
        cli,
        target,
        identity,
        opening,
        start,
        workspace,
        access,
        background,
        stream,
        pricing,
    } = context;
    let LaunchOptions {
        ref file,
        slash_commands,
        rich,
        explorer,
        bare,
        safe_mode,
        instruction_sources,
        print,
        interactive,
        streamed_input,
        provider,
        ..
    } = *options;
    let resume = &target.resume;
    let print_id = &identity.print_id;
    let cwd = &opening.cwd;
    let WorkspaceSettings {
        ref settings,
        mode,
        stream_json_startup,
        ..
    } = *workspace;
    let permissions = access.permissions;
    let permission_rules = &settings.permissions;
    let profile = match profile::Profile::detect(cwd) {
        Ok(profile) => profile,
        Err(error) => return Err(fail(&error)),
    };
    let protected = profile
        .as_ref()
        .map_or_else(ProtectedPaths::default, |profile| profile.protected.clone());
    if let Err(error) = permission_rules.check_required_sandbox(cwd, permissions, &protected) {
        let message = format!("Sandbox is required but unavailable: {error}");
        return Err(fail_startup(
            stream_json_startup,
            "sandbox_required_unavailable",
            &message,
            print_id.as_deref(),
        ));
    }
    if let Err(error) = startup_files::download(file, cwd, |path| {
        permission_rules.permits_confirmed_file_update(cwd, path, permissions, &protected)
    })
    .await
    {
        return Err(fail(&error));
    }
    let diff_workspace = if slash_commands && (rich || cli.background_input.is_some()) {
        let cwd = cwd.clone();
        let rules = permission_rules.clone();
        tokio::task::spawn_blocking(move || {
            Arc::new(review::comparison::Workspace::new(cwd, Some(&rules)))
        })
        .await
        .ok()
    } else {
        None
    };
    if permissions != PermissionMode::ReadOnly {
        background_sessions::pull_requests::start_refresh(background, cwd, permission_rules);
    }
    if !explorer && !bare && !safe_mode && instruction_sources.project {
        background.schedules().configure_project(
            settings::repository_worktree(cwd).unwrap_or(cwd),
            cwd,
            permissions,
            permission_rules.clone(),
            protected.clone(),
        );
    }
    let persistent_checkpoints = if !explorer && !cli.no_session_persistence {
        managed_sessions::state_directory()
            .map(|directory| {
                noa_code_tools::checkpoints::FileCheckpoints::new(
                    directory.join("file-checkpoints"),
                    cwd.clone(),
                    permission_rules.clone(),
                    permissions,
                    protected.clone(),
                )
            })
            .map_err(|error| eprintln!("Cannot prepare file checkpoints: {error}"))
            .ok()
    } else {
        None
    };
    if let Some(store) = &persistent_checkpoints {
        match settings.cleanup_period() {
            Some(period) => {
                if let Err(error) = store.sweep(period) {
                    eprintln!("Cannot clean up file checkpoints: {error}");
                }
            }
            None => eprintln!(
                "Skipping file checkpoint cleanup because the retention settings are invalid."
            ),
        }
    }
    let sdk_checkpointing = print && settings.sdk_checkpointing_requested();
    let checkpoints = if !explorer
        && (interactive && !print || sdk_checkpointing && !settings.file_checkpointing_disabled())
    {
        if cli.no_session_persistence {
            noa_code_tools::checkpoints::FileCheckpoints::temporary(
                managed_sessions::state_directory()
                    .ok()
                    .map(|directory| directory.join("file-checkpoints")),
                cwd.clone(),
                permission_rules.clone(),
                permissions,
                protected.clone(),
            )
            .map_err(|error| eprintln!("Cannot prepare file checkpoints: {error}"))
            .ok()
        } else {
            persistent_checkpoints
        }
    } else {
        None
    };
    if let Some(uuid) = &cli.rewind_files {
        let Some(store) = checkpoints.as_ref() else {
            return Err(fail("File rewinding is not enabled."));
        };
        let saved = start
            .continuing_snapshot()
            .expect("rewind resumes an existing session");
        let plan = match print_input::file_rewind_plan(store, &saved.context.file_checkpoints, uuid)
        {
            Ok(plan) => plan,
            Err(error) => return Err(fail(&error)),
        };
        match store.restore(plan) {
            Ok(report) => {
                if report.skipped > 0 {
                    eprintln!("Skipped {} paths during file rewind.", report.skipped);
                }
                println!("Files rewound to state at message {}", tui::safe_text(uuid));
                return Err(ExitCode::SUCCESS);
            }
            Err(error) => return Err(fail(&format!("cannot rewind files: {error}"))),
        }
    }
    let file_rewind = (streamed_input && checkpoints.is_some()).then(|| {
        print_input::FileRewind::new(
            start
                .continuing_snapshot()
                .map(|session| session.context.file_checkpoints.clone())
                .unwrap_or_default(),
        )
    });
    let skip_deferred_on_resume = print
        && std::env::var_os("CLAUDE_CODE_DISABLE_DEFERRED_TOOL_RESUME")
            .is_some_and(|value| value == "1");
    let startup_deferred = !skip_deferred_on_resume
        && start
            .continuing_snapshot()
            .and_then(|snapshot| snapshot.stop.as_ref())
            .is_some_and(noa_code_agent::is_deferred);
    *stream = if streamed_input {
        let input: Box<dyn Read + Send> = match cli.background_input.as_deref() {
            Some(path) => match background_sessions::Input::open(path) {
                Ok(input) => Box::new(input),
                Err(error) => return Err(fail(&format!("cannot open background input: {error}"))),
            },
            None => Box::new(io::stdin()),
        };
        let incoming = match stream.take() {
            Some(incoming) => Ok(incoming),
            None => print_input::Stream::spawn(
                BufReader::new(input),
                cli.replay_user_messages,
                startup_deferred || sdk_checkpointing && resume.is_some(),
            ),
        };
        match incoming {
            Ok(stream) => {
                let mut stream = stream
                    .with_launch_mode(mode)
                    .with_background_approvals(cli.background_input.as_deref());
                stream.bind_usage_report(
                    cli.background_id.as_deref().filter(|_| slash_commands),
                    (provider.unwrap_or(Backend::Anthropic).name(), None),
                    None,
                    pricing,
                    settings.prompt_cache_ttl(),
                );
                for prompt in std::mem::take(&mut cli.background_prompts)
                    .into_iter()
                    .rev()
                {
                    stream.queue_initial_message(prompt.text, prompt.selection);
                }
                Some(stream)
            }
            Err(error) => {
                return Err(fail(&format!(
                    "cannot start reading standard input: {error}"
                )));
            }
        }
    } else {
        None
    };
    Ok((
        protected,
        FileState {
            profile,
            diff_workspace,
            checkpoints,
            file_rewind,
            skip_deferred_on_resume,
            startup_deferred,
        },
    ))
}
