use std::ffi::OsString;
use std::io;

use crate::conversation::Conversation;
use crate::goal_command::{GoalAction, apply_goal};
use crate::prompt_loop::read_next;
use crate::runtime::Terminal;
use crate::{
    background_sessions, background_tasks, goal, peer_messaging, scheduled_tasks, sessions, tui,
};

pub(crate) enum PromptTurn {
    Task(tui::Task),
    Background,
    ShellResponse,
    Detached(Option<ForegroundDestination>),
}

pub(crate) enum ForegroundDestination {
    Agents(String),
    Attach(background_sessions::PreparedAttachment),
}

impl PromptTurn {
    pub(crate) fn task(self) -> Option<tui::Task> {
        match self {
            Self::Task(task) => Some(task),
            Self::Background | Self::ShellResponse | Self::Detached(_) => None,
        }
    }
}

pub(crate) async fn next_task(
    terminal: &mut Terminal,
    composer: &mut Option<tui::Composer>,
    resume_options: &[OsString],
    mut conversation: Conversation<'_, '_>,
) -> io::Result<Option<PromptTurn>> {
    let mut command_output = None;
    loop {
        if command_output.is_none()
            && composer
                .as_ref()
                .is_some_and(tui::Composer::lays_out_command_results)
        {
            command_output = Some(tui::command_output::CommandOutput::start()?);
        }
        let task = read_next(terminal, composer, resume_options, &mut conversation).await?;
        match task {
            Some(PromptTurn::Task(mut task)) => {
                if task.scheduled.is_some() {
                    return Ok(Some(PromptTurn::Task(task)));
                }
                if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some(command) = goal::command(&task.text)
                {
                    match apply_goal(
                        command,
                        conversation.model_controls.settings,
                        terminal,
                        conversation.state,
                    )? {
                        GoalAction::Notice(report) => println!("{report}"),
                        GoalAction::Start(condition) => {
                            eprintln!("{}", goal::status_of(Some(&condition)));
                            return Ok(Some(PromptTurn::Task(tui::Task::new(goal::work_prompt(
                                &condition,
                            )))));
                        }
                    }
                    continue;
                }
                if let Some(command) = task.shell_command() {
                    if Box::pin(conversation.run_shell(command, composer.as_mut(), terminal))
                        .await?
                    {
                        return Ok(Some(PromptTurn::ShellResponse));
                    }
                    continue;
                }
                if !conversation.directories.has_prompt_hooks()
                    && terminal.slash_commands
                    && let Err(error) = conversation.mcp.expand_prompt(&mut task).await
                {
                    eprintln!(
                        "Cannot load MCP prompt: {}",
                        tui::safe_text(&error.to_string())
                    );
                    continue;
                }
                task.findings = conversation.findings.take();
                return Ok(Some(PromptTurn::Task(task)));
            }
            other => return Ok(other),
        }
    }
}

pub(crate) async fn channel_task(
    input_queued: bool,
    terminal: &mut Terminal,
    state: &mut sessions::ConversationState,
) -> io::Result<Option<PromptTurn>> {
    let stop = state.history.1.as_ref();
    if !scheduled_tasks::can_fire(stop) {
        return Ok(None);
    }
    let mut events = terminal
        .review_peer_messages(!input_queued, peer_messaging::MAX_ACCEPTED)
        .await;
    let Some(mcp) = terminal.mcp.as_ref() else {
        return Ok(None);
    };
    events.extend(mcp.take_channel_events(peer_messaging::MAX_ACCEPTED - events.len()));
    if let Some(peers) = &mcp.peers {
        let (contexts, notices) = peers.take_peer_notices();
        events.extend(contexts);
        let announcements = if events.is_empty()
            && !input_queued
            && !terminal.background.can_wake(stop)
            && !terminal.background.schedules().ready(false)
        {
            peers.announce_idle()
        } else {
            Vec::new()
        };
        terminal.show_peer_notices(notices, state.history.0.len(), Some(&mut state.journal))?;
        for notice in announcements {
            terminal.show_peer_notice(&notice);
        }
    }
    Ok((!events.is_empty()).then(|| PromptTurn::Task(tui::Task::from_channel(events))))
}

pub(crate) fn due_schedule(
    background: &background_tasks::Tasks,
    skills: &noa_code_tools::ContextFiles,
    only_wakeup: bool,
    defer_expansion: bool,
) -> Option<tui::Task> {
    let mut task = tui::Task::scheduled(background.schedules().pop(only_wakeup)?);
    if !defer_expansion && let Err(error) = task.apply_project_skill(skills) {
        eprintln!("Cannot load scheduled skill: {error}");
    }
    Some(task)
}
