use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use noa_code_agent::SessionConfig;
use noa_code_tools::Approval;

use super::super::options::LaunchCli;
use super::Flow;
use crate::agent_profiles::Followups;
use crate::background_tasks::Tasks;
use crate::conversation::{Conversation, background_prompt, transfer_background};
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::print_wait::PrintWait;
use crate::prompt_turn::{ForegroundDestination, PromptTurn, due_schedule, next_task};
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::{fail, finish_background_budget, prompt_input_exit};
use crate::runtime::{Runtime, Terminal};
use crate::sdk_hooks::EndReason;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::side_questions::Threads;
use crate::tui::Task;
use crate::tui::notification_channel::NotificationChannel;
use crate::{background_sessions, config_controls, model_controls, print_output, tui, worktree};

pub(super) struct NextTurnContext<'a, 'b> {
    pub(super) after_initial_message: &'a mut Option<Task>,
    pub(super) api: &'a Api,
    pub(super) approve: Approval,
    pub(super) automatic_storage: bool,
    pub(super) background: &'a Tasks,
    pub(super) background_result: Option<(bool, bool)>,
    pub(super) background_shell: bool,
    pub(super) background_turn_ready: bool,
    pub(super) cli: &'a LaunchCli,
    pub(super) completed_turn: bool,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) config_controls: &'a mut config_controls::Controls<'b>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) custom_worktree: &'a mut Option<worktree::hooks::Launch>,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) first_session_id: &'a mut Option<String>,
    pub(super) foreground_destination: &'a mut Option<ForegroundDestination>,
    pub(super) format: print_output::Format,
    pub(super) interactive: bool,
    pub(super) mcp_connections: &'a Connections,
    pub(super) mcp_restore: Option<(Option<bool>, NotificationChannel)>,
    pub(super) model_controls: &'a mut model_controls::Controls<'b>,
    pub(super) notification_channel: NotificationChannel,
    pub(super) paused_for_background: bool,
    pub(super) pending_findings: &'a mut Option<String>,
    pub(super) pending_handoff: &'a mut Option<String>,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) previous: &'a mut Option<crate::conversation::PreviousConversation>,
    pub(super) print: bool,
    pub(super) print_wait: &'a PrintWait,
    pub(super) provider: Backend,
    pub(super) recap_finished: Option<Instant>,
    pub(super) respond_to_bash_commands: bool,
    pub(super) response_finished: Option<Instant>,
    pub(super) resume_options: &'a Vec<OsString>,
    pub(super) review_model: &'a Option<String>,
    pub(super) review_provider: Backend,
    pub(super) rich: bool,
    pub(super) runtime: &'a mut Runtime,
    pub(super) save_next: &'a mut bool,
    pub(super) scheduled_turn: bool,
    pub(super) session_config: &'a mut SessionConfig,
    pub(super) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    pub(super) shell_tool: &'a Option<noa_code_tools::Bash>,
    pub(super) side_thread: &'a mut Threads,
    pub(super) slash_commands: bool,
    pub(super) state: &'a mut ConversationState,
    pub(super) status: ExitCode,
    pub(super) streamed_input: bool,
    pub(super) subagent_followups: &'a Followups,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
}

pub(super) async fn finish_turn(context: NextTurnContext<'_, '_>) -> Flow {
    let NextTurnContext {
        after_initial_message,
        api,
        approve,
        automatic_storage,
        background,
        background_result,
        background_shell,
        mut background_turn_ready,
        cli,
        completed_turn,
        composer,
        config_controls,
        context_files,
        custom_worktree,
        cwd,
        directories,
        first_session_id,
        foreground_destination,
        format,
        interactive,
        mcp_connections,
        mcp_restore,
        model_controls,
        notification_channel,
        paused_for_background,
        pending_findings,
        pending_handoff,
        permission_rules,
        plugin_reload,
        previous,
        print,
        print_wait,
        provider,
        recap_finished,
        respond_to_bash_commands,
        response_finished,
        resume_options,
        review_model,
        review_provider,
        rich,
        runtime,
        save_next,
        scheduled_turn,
        session_config,
        session_end,
        shell_tool,
        side_thread,
        slash_commands,
        state,
        status,
        streamed_input,
        subagent_followups,
        task,
        terminal,
    } = context;
    if let (Some(input), Some((failed, missing_gateway))) =
        (cli.background_input.as_deref(), background_result)
        && let Err(error) = background_sessions::record_agent_view_result(
            input,
            failed,
            scheduled_turn,
            missing_gateway,
        )
    {
        eprintln!("Cannot record background turn result: {error}");
    }
    if streamed_input {
        return Flow::NextTurn;
    }
    if !interactive {
        if status == ExitCode::SUCCESS
            && let Some(mut next) = after_initial_message.take()
        {
            if !directories.has_prompt_hooks()
                && let Err(error) = next.apply_project_skill(context_files)
            {
                return Flow::Exit(fail(&format!("cannot load skill: {error}")));
            }
            if !directories.has_prompt_hooks()
                && slash_commands
                && let Err(error) = mcp_connections.expand_prompt(&mut next).await
            {
                return Flow::Exit(fail(&format!("cannot load MCP prompt: {error}")));
            }
            if format == print_output::Format::StreamJson
                && let Some(output) = &mut terminal.structured_output
                && let Err(error) = output.begin_input_turn(None, None)
            {
                return Flow::Exit(fail(&format!("cannot begin the next turn: {error}")));
            }
            *task = Some(next);
            return Flow::NextTurn;
        }
        if print && format != print_output::Format::Json {
            background_turn_ready =
                match Box::pin(print_wait.next_turn(terminal, state, approve)).await {
                    Ok(ready) => ready,
                    Err(error) => return Flow::Exit(fail(&error.to_string())),
                };
            if background.spend().exhausted() {
                return Flow::Exit(finish_background_budget(terminal).await);
            }
        }
        if background_turn_ready {
            *task = due_schedule(
                background,
                context_files,
                true,
                directories.has_prompt_hooks(),
            );
            if format == print_output::Format::StreamJson {
                terminal
                    .structured_output
                    .as_mut()
                    .expect("stream output")
                    .begin_background_turn();
            }
            return Flow::NextTurn;
        }
        if print {
            terminal.finish_background().await;
        }
        return Flow::Exit(status);
    }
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
    if composer
        .as_ref()
        .is_some_and(|composer| composer.exit_requested)
    {
        return Flow::Exit(prompt_input_exit(session_end, ExitCode::SUCCESS));
    }
    if paused_for_background {
        let request = composer.as_mut().and_then(|composer| {
            composer
                .take_background_request()
                .map(|request| (request, composer))
        });
        let detached = match request {
            Some((tui::BackgroundRequest::Agents, composer)) => conversation
                .background_for_agents(resume_options, composer, rich)
                .await
                .map(Some),
            Some((tui::BackgroundRequest::Command(command), _)) => {
                let (_, prompt) = background_prompt(&command).expect("background command");
                transfer_background(&mut conversation, resume_options, false, prompt, rich)
                    .await
                    .then_some(None)
            }
            None => None,
        };
        if let Some(selection) = detached {
            *foreground_destination = selection.map(ForegroundDestination::Agents);
            *session_end = None;
            *custom_worktree = None;
            return Flow::Exit(ExitCode::SUCCESS);
        }
        *task = None;
        return Flow::NextTurn;
    }
    if completed_turn && terminal.slash_commands && !print {
        match conversation.runtime.permissions.offer_auto_mode_setup(rich) {
            Ok(true) => conversation.setup_auto_mode(rich).await,
            Ok(false) => {}
            Err(error) => eprintln!("Auto mode setup: {}", tui::safe_text(&error.to_string())),
        }
    }
    terminal.idle_prompt = response_finished.and_then(|finished| {
        tui::IdlePrompt::start(finished, directories, cwd, background, notification_channel)
    });
    if let (Some(composer), Some(finished)) = (&composer, recap_finished) {
        composer.arm_recap(conversation.state, finished, || {
            conversation
                .model_controls
                .clients(conversation.provider, conversation.api, conversation.config)
                .0
        });
    }
    *task = match Box::pin(next_task(terminal, composer, resume_options, conversation)).await {
        Ok(Some(PromptTurn::Detached(selection))) => {
            *foreground_destination = selection;
            *session_end = None;
            *custom_worktree = None;
            return Flow::Exit(ExitCode::SUCCESS);
        }
        Ok(Some(turn)) => turn.task(),
        Ok(None) => {
            let status = if state.history.1.is_none() {
                ExitCode::SUCCESS
            } else {
                status
            };
            return Flow::Exit(prompt_input_exit(session_end, status));
        }
        Err(e) => return Flow::Exit(fail(&e.to_string())),
    };
    Flow::Proceed(())
}
