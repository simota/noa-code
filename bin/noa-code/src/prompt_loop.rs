use std::ffi::OsString;
use std::io::{self};

use noa_code_noa::{AgentState, TerminalTab};

use crate::conversation::Conversation;
use crate::prompt_turn::PromptTurn;
use crate::providers::Backend;
use crate::runtime::Terminal;
use crate::{model_controls, sessions, settings, tui};

mod composed;
mod plain;

pub(crate) async fn read_next(
    terminal: &mut Terminal,
    composer: &mut Option<tui::Composer>,
    resume_options: &[OsString],
    conversation: &mut Conversation<'_, '_>,
) -> io::Result<Option<PromptTurn>> {
    let Some(composer) = composer else {
        return plain::read_plain(terminal, resume_options, conversation).await;
    };
    terminal.reporter.report(AgentState::Idle);
    composed::read_composed(terminal, composer, resume_options, conversation).await
}

pub(crate) fn choose_session_thinking(
    controls: &model_controls::Controls<'_>,
    provider: Backend,
    model: Option<&str>,
) -> io::Result<()> {
    if let Some(reason) = controls.thinking_lock(provider, model) {
        println!("{reason}");
    } else if let Some(enabled) = tui::select_thinking(controls.thinking().enabled())? {
        controls.set_session_thinking(enabled);
        println!("{}", tui::thinking_result(enabled));
    }
    Ok(())
}

pub(crate) fn update_tab_title(
    state: &sessions::ConversationState,
    settings: &settings::Settings,
    next: Option<&tui::Task>,
) {
    if settings.terminal_title_from_rename()
        && let Some(name) = state.journal.name()
    {
        TerminalTab::set_title(Some(&name));
        return;
    }
    let title = state
        .journal
        .context()
        .generated_title
        .as_deref()
        .or_else(|| {
            sessions::first_user_task(&state.history.0, state.journal.task_inputs()).or_else(|| {
                next.filter(|task| task.scheduled.is_none())
                    .map(|task| task.text.as_str())
            })
        });
    TerminalTab::set_title(title);
}
