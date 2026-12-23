use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{SessionConfig, is_conversation_ended};
use noa_code_core::StopReason;

use super::arguments::LaunchOptions;
use crate::agent_profiles::Followups;
use crate::background_tasks::Tasks;
use crate::conversation::PreviousConversation;
use crate::conversation::{Conversation, background_prompt, show_tasks, transfer_background};
use crate::goal_command::{GoalAction, apply_goal, local_goal};
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::prompt_turn::{ForegroundDestination, PromptTurn, next_task};
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::{fail, prompt_input_exit};
use crate::runtime::{Runtime, Terminal};
use crate::sdk_hooks::EndReason;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::side_questions::Threads;
use crate::tui::notification_channel::NotificationChannel;
use crate::{
    background_tasks, config_controls, goal, ide, import_config, mcp, model_controls, recap,
    settings, shell_mode, tui, usage_view, workflows, worktree,
};

pub(super) struct InitialCommandContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) api: &'a Api,
    pub(super) background: &'a Tasks,
    pub(super) background_shell: bool,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) config_controls: &'a mut config_controls::Controls<'b>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) first_session_id: &'a mut Option<String>,
    pub(super) foreground_destination: &'a mut Option<ForegroundDestination>,
    pub(super) initial_local_command: bool,
    pub(super) mcp_connections: &'a Connections,
    pub(super) mcp_restore: Option<(Option<bool>, NotificationChannel)>,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) pending_findings: &'a mut Option<String>,
    pub(super) pending_handoff: &'a mut Option<String>,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) previous: &'a mut Option<PreviousConversation>,
    pub(super) provider: Backend,
    pub(super) respond_to_bash_commands: bool,
    pub(super) resume_options: &'a Vec<OsString>,
    pub(super) review_model: &'a Option<String>,
    pub(super) runtime: &'a mut Runtime,
    pub(super) save_next: &'a mut bool,
    pub(super) session_config: &'a mut SessionConfig,
    pub(super) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    pub(super) settings: &'a settings::Settings,
    pub(super) shell_tool: &'a Option<noa_code_tools::Bash>,
    pub(super) side_thread: &'a mut Threads,
    pub(super) state: &'a mut ConversationState,
    pub(super) status: ExitCode,
    pub(super) subagent_followups: &'a Followups,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
}

pub(super) async fn run_initial_command(
    context: InitialCommandContext<'_, '_>,
) -> Result<(), ExitCode> {
    let InitialCommandContext {
        options,
        api,
        background,
        background_shell,
        mut composer,
        config_controls,
        context_files,
        custom_worktree,
        cwd,
        directories,
        first_session_id,
        foreground_destination,
        initial_local_command,
        mcp_connections,
        mcp_restore,
        model_controls,
        pending_findings,
        pending_handoff,
        permission_rules,
        plugin_reload,
        previous,
        provider,
        respond_to_bash_commands,
        resume_options,
        review_model,
        runtime,
        save_next,
        session_config,
        session_end,
        settings,
        shell_tool,
        side_thread,
        state,
        status,
        subagent_followups,
        task,
        terminal,
    } = context;
    let LaunchOptions {
        approve,
        automatic_storage,
        interactive,
        interactive_terminal,
        review_provider,
        rich,
        slash_commands,
        ..
    } = *options;
    let closed = state.history.1.as_ref().is_some_and(is_conversation_ended);
    let initial_command = task.as_ref().filter(|_| slash_commands || closed);
    let initial_shell = task.as_ref().and_then(tui::Task::shell_command);
    let initial_resume = initial_command.filter(|_| closed).and_then(|task| {
        let text = task.text.trim();
        let (command, args) = text.split_once(' ').unwrap_or((text, ""));
        matches!(command, "/resume" | "/continue").then(|| {
            let choice = args.trim();
            (!choice.is_empty()).then(|| Path::new(choice))
        })
    });
    let initial_clear = initial_command.and_then(|task| tui::clear_command(&task.text));
    let initial_branch = initial_command.and_then(|task| tui::branch_command(&task.text));
    let initial_fork = initial_command
        .filter(|task| !closed && !task.has_attachments())
        .and_then(|task| runtime.forks.command(&task.text));
    let initial_background = initial_command
        .filter(|_| !closed && initial_fork.is_none())
        .and_then(|task| background_prompt(&task.text));
    let initial_rewind = initial_command.and_then(|task| tui::rewind_command(&task.text));
    let initial_cd = initial_command.and_then(|task| tui::cd_command(&task.text));
    let initial_context = initial_command.and_then(|task| tui::context_command(&task.text));
    let initial_usage = initial_command.and_then(|task| usage_view::command(&task.text));
    let initial_recap = slash_commands
        && initial_command
            .is_some_and(|task| !task.has_attachments() && recap::command(&task.text));
    let initial_side_question = initial_command.and_then(|task| tui::side_question(&task.text));
    let initial_copy = initial_command.and_then(|task| tui::copy_command(&task.text));
    let initial_export = initial_command
        .filter(|task| slash_commands && !task.has_attachments())
        .and_then(|task| tui::export::command(&task.text));
    let initial_goal = initial_command
        .filter(|task| slash_commands && !task.has_attachments())
        .and_then(|task| goal::command(&task.text))
        .filter(|command| local_goal(*command, settings));
    let initial_color = initial_command.and_then(|task| tui::color_command(&task.text));
    let initial_model = initial_command.and_then(|task| model_controls::Command::parse(&task.text));
    let initial_mcp = initial_command.is_some_and(|task| {
        !task.has_attachments() && mcp::SlashCommand::parse(&task.text).is_some()
    });
    let initial_ide =
        initial_command.is_some_and(|task| !task.has_attachments() && ide::command(&task.text));
    let initial_status = slash_commands
        && initial_command
            .is_some_and(|task| !task.has_attachments() && task.text.trim() == "/status");
    let initial_doctor = initial_command
        .is_some_and(|task| !task.has_attachments() && plugin_reload.local_doctor(&task.text));
    let initial_import = initial_command
        .filter(|task| slash_commands && !task.has_attachments())
        .and_then(|task| import_config::command(&task.text));
    let initial_tasks =
        initial_command.and_then(|task| background_tasks::Command::parse(&task.text));
    let initial_workflows = initial_command.is_some_and(|task| {
        !task.has_attachments()
            && (workflows::runtime::Command::parse(&task.text).is_some()
                || matches!(
                    tui::split_command(&task.text).0,
                    "/deep-research" | "/workflow-authoring"
                ))
    });
    let pending_shell_response = task.is_none() && shell_mode::awaiting_response(&state.history);
    let pending_background =
        task.is_none() && terminal.background.can_wake(state.history.1.as_ref());
    if interactive
        && !pending_background
        && !(pending_shell_response && respond_to_bash_commands)
        && (closed
            || initial_shell.is_some()
            || initial_clear.is_some()
            || initial_branch.is_some()
            || initial_fork.is_some()
            || initial_background.is_some()
            || initial_rewind.is_some()
            || initial_cd.is_some()
            || initial_context.is_some()
            || initial_usage.is_some()
            || initial_recap
            || initial_side_question.is_some()
            || initial_copy.is_some()
            || initial_export.is_some()
            || initial_goal.is_some()
            || initial_color.is_some()
            || initial_model.is_some()
            || initial_mcp
            || initial_ide
            || initial_status
            || initial_doctor
            || initial_import.is_some()
            || initial_tasks.is_some()
            || initial_workflows
            || initial_local_command
            || task.is_none()
                && (rich
                    || state.history.0.is_empty()
                    || state.history.1 == Some(StopReason::Interrupted)
                    || state.report.is_some()
                    || pending_shell_response))
    {
        let mut conversation = Conversation {
            state,
            previous,
            handoff: pending_handoff,
            config: session_config,
            runtime,
            permission_rules,
            model_controls,
            config_controls,
            provider,
            api,
            mcp: mcp_connections,
            mcp_restore,
            reviewer: (review_provider, review_model.as_deref()),
            findings: pending_findings,
            save_next,
            first_session_id,
            automatic_storage,
            respond_to_bash_commands,
            background_shell,
            shell_tool: shell_tool.as_ref(),
            context_files,
            plugin_reload,
            directories,
            side_thread,
            subagent_followups,
            background,
        };
        if let Some(choice) = initial_resume
            && let Some(destination) = conversation
                .resume(choice, resume_options, composer.as_ref(), rich)
                .await
        {
            *foreground_destination = Some(destination);
            *session_end = None;
            *custom_worktree = None;
            return Err(ExitCode::SUCCESS);
        }
        if let Some(args) = initial_import {
            import_config::interactive(args, &conversation.config.cwd, rich).await;
        }
        if let Some(prompt) = initial_fork
            && let Err(error) = conversation.launch_fork(prompt, terminal, approve)
        {
            return Err(fail(&error.to_string()));
        }
        if let Some((copy, prompt)) = initial_background
            && transfer_background(&mut conversation, resume_options, copy, prompt, rich).await
        {
            *session_end = None;
            *custom_worktree = None;
            return Err(ExitCode::SUCCESS);
        }
        let shell_response = match initial_shell {
            Some(command) => {
                match Box::pin(conversation.run_shell(command, composer.as_mut(), terminal)).await {
                    Ok(respond) => respond,
                    Err(error) => return Err(fail(&error.to_string())),
                }
            }
            None => false,
        };
        if let Some(name) = initial_clear
            && conversation.clear(name, terminal).await
            && let Some(composer) = &mut composer
        {
            composer.reset_conversation();
        }
        if let Some(name) = initial_branch {
            conversation.branch(name, terminal).await;
        }
        if let Some((_, argument)) = initial_rewind
            && let Err(error) =
                Box::pin(conversation.rewind(argument, composer.as_mut(), terminal)).await
        {
            return Err(fail(&error.to_string()));
        }
        if let Some(path) = initial_cd
            && let Err(error) = conversation
                .change_directory(path, resume_options, rich)
                .await
        {
            eprintln!("Cannot change working directory: {error}");
        }
        if let Some(all) = initial_context
            && let Err(error) = conversation.show_context(
                all,
                composer
                    .as_ref()
                    .is_some_and(tui::Composer::fullscreen)
                    .then_some(terminal),
                rich,
            )
        {
            return Err(fail(&error.to_string()));
        }
        if let Some(command) = initial_usage
            && let Err(error) = conversation
                .show_usage(command, rich, composer.as_mut())
                .await
        {
            return Err(fail(&error.to_string()));
        }
        if let Some(question) = initial_side_question
            && let Err(error) = conversation.side_question(question, rich, terminal).await
        {
            return Err(fail(&error.to_string()));
        }
        if initial_recap {
            if let Some(composer) = &composer {
                composer.cancel_recap();
            }
            conversation.show_recap().await;
        }
        if let Some(argument) = initial_copy {
            conversation.copy_answer(argument, rich);
        }
        if let Some(argument) = initial_export {
            conversation.export(argument, rich);
        }
        if let Some(command) = initial_goal {
            match apply_goal(command, settings, terminal, conversation.state) {
                Ok(GoalAction::Notice(report)) => println!("{report}"),
                Ok(GoalAction::Start(_)) => unreachable!("validated local goal command"),
                Err(error) => return Err(fail(&error.to_string())),
            }
        }
        if let Some(argument) = initial_color
            && let Err(error) = conversation.color(argument)
        {
            return Err(fail(&error.to_string()));
        }
        if let Some(command) = initial_model
            && let Err(error) = conversation.select_model(command, composer.as_mut()).await
        {
            return Err(fail(&error.to_string()));
        }
        if initial_mcp && let Err(error) = mcp_connections.show(rich).await {
            return Err(fail(&error.to_string()));
        }
        if initial_ide {
            let report = terminal.ide_report(cwd, rich, interactive_terminal).await;
            if !report.is_empty() {
                println!("{report}");
            }
        }
        if initial_status
            && let Err(error) = conversation.show_status(composer.as_ref(), terminal.ide.as_ref())
        {
            return Err(fail(&error.to_string()));
        }
        if initial_doctor
            && let Some(command) = initial_command
            && let Err(error) = conversation
                .show_doctor(&command.text, rich, composer.as_mut())
                .await
        {
            return Err(fail(&error.to_string()));
        }
        if let Some(command) = initial_tasks {
            if rich {
                if let Err(error) = conversation.show_tasks(command, terminal).await {
                    return Err(fail(&error.to_string()));
                }
            } else {
                show_tasks(background, command);
            }
        }
        *task = if shell_response {
            None
        } else {
            match Box::pin(next_task(terminal, composer, resume_options, conversation)).await {
                Ok(Some(PromptTurn::Detached(selection))) => {
                    *foreground_destination = selection;
                    *session_end = None;
                    *custom_worktree = None;
                    return Err(ExitCode::SUCCESS);
                }
                Ok(Some(turn)) => turn.task(),
                Ok(None) => return Err(prompt_input_exit(session_end, status)),
                Err(e) => return Err(fail(&e.to_string())),
            }
        };
    }
    Ok(())
}
