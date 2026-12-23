use std::path::PathBuf;
use std::process::ExitCode;

use noa_code_agent::SessionConfig;
use noa_code_tools::hooks::ShellDirectory;

use super::arguments::LaunchOptions;
use crate::background_tasks::Tasks;
use crate::mcp::Connections;
use crate::mcp::tasks::SavedTask;
use crate::run_exit::fail;
use crate::runtime::Terminal;
use crate::sdk_hooks::StartFeedback;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::startup_input::{apply_session_start_feedback, session_start_input};
use crate::tui::notification_channel::NotificationChannel;
use crate::{mcp, permission_controls, sdk_hooks, worktree};

pub(super) struct SessionRecordContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) background: &'a Tasks,
    pub(super) carried_mcp_tasks: Vec<mcp::tasks::Carried>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) custom_rebind: bool,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) foreground_handoff: bool,
    pub(super) mcp_connections: &'a Connections,
    pub(super) mcp_restore: Option<(Option<bool>, NotificationChannel)>,
    pub(super) missed_wakeup: bool,
    pub(super) name: &'a Option<String>,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) permission_named_at_launch: bool,
    pub(super) record_model: bool,
    pub(super) record_wakeups: bool,
    pub(super) recover_workspace: bool,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) saved_config_permission_changed: bool,
    pub(super) session_config: &'a SessionConfig,
    pub(super) startup_feedback: StartFeedback,
    pub(super) startup_mcp_tasks: Vec<SavedTask>,
    pub(super) state: &'a mut ConversationState,
    pub(super) terminal: &'a mut Terminal,
    pub(super) use_routing: bool,
}

pub(super) async fn record_session_state(
    context: SessionRecordContext<'_>,
) -> Result<(), ExitCode> {
    let SessionRecordContext {
        options,
        background,
        carried_mcp_tasks,
        context_files,
        custom_rebind,
        custom_worktree,
        cwd,
        directories,
        foreground_handoff,
        mcp_connections,
        mcp_restore,
        missed_wakeup,
        name,
        permission_controls,
        permission_named_at_launch,
        record_model,
        record_wakeups,
        recover_workspace,
        saved_config,
        saved_config_permission_changed,
        session_config,
        startup_feedback,
        startup_mcp_tasks,
        state,
        terminal,
        use_routing,
    } = context;
    let LaunchOptions { move_session, .. } = *options;
    if let Some((terminal, channel)) = mcp_restore {
        background.restore_carried_mcp_tasks(carried_mcp_tasks, mcp_connections, terminal, channel);
        background.follow_saved_mcp_tasks(startup_mcp_tasks, mcp_connections, terminal, channel);
    }
    if (foreground_handoff || missed_wakeup)
        && let Err(error) = state
            .journal
            .record_scheduled_tasks(background.schedules().snapshot(record_wakeups))
    {
        return Err(fail(&format!("cannot save scheduled tasks: {error}")));
    }
    if missed_wakeup {
        terminal.structured_output.as_mut().expect("background output").event(serde_json::json!({
            "type":"system",
            "subtype":"loop_wakeup_missed",
            "message":"The self-paced loop's wakeup passed while the background session was stopped. Ask the session to continue the loop if you still need it.",
        }));
    }
    if let Some(custom) = custom_worktree.as_ref() {
        let rebind = (custom_rebind && !state.journal.is_saved())
            .then_some((cwd.as_path(), session_config.system.as_str()));
        if let Err(error) = state.journal.bind_worktree(custom.worktree.clone(), rebind) {
            return Err(fail(&format!("cannot save session worktree: {error}")));
        }
    }
    if recover_workspace {
        if let Err(error) = state
            .journal
            .recover_working_directory(cwd, &session_config.system)
        {
            return Err(fail(&format!(
                "cannot save the recovered working directory: {error}"
            )));
        }
        eprintln!("The saved working directory is missing. Resuming in {cwd:?}.");
    }
    if move_session {
        if !custom_rebind
            && let Err(error) = state.journal.change_directory(cwd, &session_config.system)
        {
            return Err(fail(&format!("cannot save the working directory: {error}")));
        }
        let input = session_start_input(
            directories.session_id().as_deref().unwrap_or_default(),
            cwd,
            &state.journal,
            permission_controls,
            session_config,
        );
        sdk_hooks::MainShell {
            directories: directories.clone(),
            input,
            sdk: None,
        }
        .changed(&saved_config.expect("moving an existing session").cwd, cwd)
        .await;
        println!("Changed working directory to {cwd:?}.");
    }
    if (recover_workspace || move_session || custom_rebind)
        && let Err(error) = state.record_git_branch(cwd)
    {
        return Err(fail(&format!("cannot save the Git branch: {error}")));
    }
    if saved_config_permission_changed {
        if !permission_named_at_launch {
            state
                .journal
                .defer_permission_mode(&session_config.permissions);
        } else if let Err(error) = state
            .journal
            .select_permission_mode(&session_config.permissions)
        {
            return Err(fail(&format!("cannot save the permission mode: {error}")));
        }
    }
    if record_model
        && let Err(error) = state
            .journal
            .select_model(&session_config.model, &session_config.effort)
    {
        return Err(fail(&format!("cannot save model selection: {error}")));
    }
    if let Some(name) = name
        && (!use_routing || state.journal.name().is_none())
        && let Err(error) = state.journal.rename(name)
    {
        return Err(fail(&format!("cannot name the session: {error}")));
    }
    apply_session_start_feedback(
        startup_feedback,
        terminal,
        &mut state.journal,
        context_files,
    );
    Ok(())
}
