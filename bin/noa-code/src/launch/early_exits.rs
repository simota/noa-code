use std::process::ExitCode;

use noa_code_core::StopReason;
use noa_code_noa::Reporter;
use noa_code_tools::ClaudePermissionMode;

use super::agent_selection::AgentSelection;
use super::arguments::LaunchOptions;
use super::model_choice::StartupModel;
use super::options::LaunchCli;
use super::session_opening::{SessionIdentity, SessionOpening};
use super::session_target::SessionTarget;
use crate::compaction_report::{
    COMPACTION_UNAVAILABLE, CompactionReport, finish_compaction, print_clear,
};
use crate::print_notices::{local_print_notice, write_local_notice, write_print_report};
use crate::providers::{self, Backend};
use crate::run_exit::{fail, finish_report};
use crate::runtime::Terminal;
use crate::session_start::SessionStart;
use crate::{background_tasks, print_output, sdk_hooks, settings, tui, worktree};

pub(super) struct TaskStart {
    pub(super) after_initial_message: Option<tui::Task>,
    pub(super) supplied_initial_message: bool,
    pub(super) resume_paused_turn: bool,
    pub(super) automatic_resume: Option<String>,
    pub(super) startup_backend: Backend,
}

pub(super) struct EarlyExitContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) target: &'a SessionTarget,
    pub(super) identity: &'a SessionIdentity,
    pub(super) opening: &'a SessionOpening,
    pub(super) start: &'a mut SessionStart<'b>,
    pub(super) structured_output: &'a mut Option<print_output::Output>,
    pub(super) settings: &'a settings::Settings,
    pub(super) agents: &'a mut AgentSelection,
    pub(super) permissions_label: &'static str,
    pub(super) startup_model: &'a StartupModel,
    pub(super) startup_feedback: &'a mut sdk_hooks::StartFeedback,
    pub(super) custom_worktree: &'a Option<worktree::hooks::Launch>,
    pub(super) background: &'a background_tasks::Tasks,
}

pub(super) async fn handle_early_exits(
    context: EarlyExitContext<'_, '_>,
) -> Result<TaskStart, ExitCode> {
    let EarlyExitContext {
        options,
        cli,
        target,
        identity,
        opening,
        start,
        structured_output,
        settings,
        agents,
        permissions_label,
        startup_model,
        startup_feedback,
        custom_worktree,
        background,
    } = context;
    let LaunchOptions {
        print,
        streamed_input,
        slash_commands,
        interactive,
        review,
        provider,
        usage,
        ..
    } = *options;
    let SessionTarget {
        ref name,
        ref resume,
        ..
    } = *target;
    let foreground_copy = identity.foreground_copy;
    let SessionOpening {
        ref cwd,
        custom_rebind,
        ..
    } = *opening;
    let saved_config = opening.original_config.as_ref();
    let AgentSelection {
        prompt_supplied,
        ref session_agent,
        ref agent_names,
        ref mut task,
        ..
    } = *agents;
    let model = &startup_model.model;
    let directories = &settings.directories;
    let permission_rules = &settings.permissions;
    let mut after_initial_message = None;
    let initial_message = startup_feedback.initial_message.take().filter(|_| print);
    let supplied_initial_message = initial_message.is_some();
    if let Some(initial) = initial_message {
        after_initial_message = task.replace(tui::Task::new(initial));
    }
    let resume_paused_turn =
        cli.background_input.is_some() && !cli.fork_session && start.has_paused_turn();
    let automatic_resume = if print
        && !foreground_copy
        && !supplied_initial_message
        && (streamed_input
            || !slash_commands
            || task
                .as_ref()
                .is_none_or(|task| !task.text.trim_start().starts_with('/')))
    {
        start
            .continuing_snapshot()
            .and_then(|saved| saved.sigterm_transcript_millis)
            .and_then(|millis| settings.interrupted_turn_resume_prompt(millis))
    } else {
        None
    };
    if !interactive
        && cli.rewind_files.is_none()
        && !streamed_input
        && !prompt_supplied
        && !supplied_initial_message
        && !custom_rebind
        && let Some((stop, report)) = start.recorded_report()
        && (!review || *stop != StopReason::EndTurn)
    {
        let (stop, report) = (stop.clone(), report.to_owned());
        match std::mem::replace(start, SessionStart::Fresh).activate() {
            Ok(Some(session)) => {
                let mut journal = session.into_journal();
                if let Some(custom) = custom_worktree.as_ref()
                    && let Err(error) = journal.bind_worktree(custom.worktree.clone(), None)
                {
                    return Err(fail(&format!("cannot save session worktree: {error}")));
                }
                if let Some(name) = startup_feedback.title.as_ref().or(name.as_ref())
                    && let Err(error) = journal.rename(name)
                {
                    return Err(fail(&format!("cannot name the session: {error}")));
                }
            }
            Ok(None) => {}
            Err(error) => return Err(fail(&error)),
        }
        if let Err(error) = write_print_report(structured_output.as_mut(), &stop, &report) {
            return Err(fail(&format!("cannot write the result: {error}")));
        }
        return Err(finish_report(&stop, &report, &mut Reporter::from_env()));
    }
    if task
        .as_ref()
        .is_some_and(|task| task.text.trim().is_empty())
        || task.is_none() && resume.is_none() && !interactive && !streamed_input
    {
        return Err(fail("give a task or --task-file"));
    }
    if !streamed_input && automatic_resume.is_some() {
        after_initial_message = task.take();
    }
    let startup_backend = provider.unwrap_or_else(|| match saved_config {
        Some(config) if config.provider == "openai" => Backend::Openai,
        _ => Backend::Anthropic,
    });
    if let Err(error) = providers::check_allowed_providers(startup_backend, settings) {
        return Err(fail(&error));
    }
    if print
        && !streamed_input
        && slash_commands
        && (matches!(start, SessionStart::Fresh) || settings.compaction_disabled())
        && task
            .as_ref()
            .is_some_and(|task| tui::compact_command(&task.text).is_some())
    {
        return Err(finish_compaction(
            if settings.compaction_disabled() {
                CompactionReport::Blocked(COMPACTION_UNAVAILABLE.into())
            } else {
                CompactionReport::Empty
            },
            &mut Terminal::new(false, usage, print, std::mem::take(structured_output)),
            true,
        )
        .unwrap_or_else(|error| fail(&format!("cannot write the result: {error}"))));
    }
    if let Some((command, name)) = (print && !streamed_input && slash_commands)
        .then(|| {
            task.as_ref()
                .and_then(|task| tui::clear_invocation(&task.text))
        })
        .flatten()
    {
        let mode = permissions_label
            .parse()
            .unwrap_or(ClaudePermissionMode::Manual);
        let backend = startup_backend;
        let model = match backend.model(
            model
                .clone()
                .or_else(|| saved_config.map(|config| config.model.clone())),
        ) {
            Ok(model) => model,
            Err(error) => return Err(fail(&error)),
        };
        let model = settings.request_model(backend, &model, false);
        return Err(print_clear(
            std::mem::replace(start, SessionStart::Fresh),
            (command, name),
            structured_output.as_mut(),
            (cwd, directories, mode),
            |output| {
                output.set_connection_info(backend.sdk_connection_info(settings, None));
                output.init(
                    cwd,
                    &model,
                    mode.name(),
                    Vec::new(),
                    false,
                    &permission_rules.additional_directories(),
                )
            },
        )
        .await);
    }
    if print
        && !streamed_input
        && slash_commands
        && let Some(command) = task
            .as_ref()
            .and_then(|task| background_tasks::Command::parse(&task.text))
    {
        let report = background.command(command);
        if let Err(error) = write_local_notice(structured_output.as_mut(), &report) {
            return Err(fail(&format!("cannot write the result: {error}")));
        }
        return Err(finish_report(
            &StopReason::EndTurn,
            &report,
            &mut Reporter::from_env(),
        ));
    }
    if print
        && !streamed_input
        && slash_commands
        && let Some(notice) = task
            .as_ref()
            .and_then(|task| local_print_notice(&task.text, settings.compaction_disabled()))
    {
        if let Err(error) = notice.write(structured_output.as_mut()) {
            return Err(fail(&format!("cannot write the result: {error}")));
        }
        return Err(finish_report(
            &StopReason::EndTurn,
            notice.report(),
            &mut Reporter::from_env(),
        ));
    }
    if let Some(output) = structured_output.as_mut() {
        output.set_agents(
            session_agent.as_ref().map(|agent| agent.name.clone()),
            agent_names.iter().cloned().collect(),
        );
    }
    Ok(TaskStart {
        after_initial_message,
        supplied_initial_message,
        resume_paused_turn,
        automatic_resume,
        startup_backend,
    })
}
