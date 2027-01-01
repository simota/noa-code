use super::editor::Editor;
use super::input_mode::InputMode;
use super::mentions::EditorWorkspace;
use super::prompt::Prompt;
use super::prompt_keys::{Action, EditorInput, PromptMode, edit_reply_key};
use super::read_editor::{EditorTiming, read_editor};
use super::text::safe_text;
use super::working::with_async_dialog;
use super::{
    approval_choices, keybindings, plain, screen_reader, terminal_events as event, working,
};
use crate::runtime::active_interrupt;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::EndSynchronizedUpdate;
use noa_code_tools::ApprovalCountdown;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, Instant};

pub(crate) fn read_dialog() -> io::Result<Option<String>> {
    read_reply(None, None)
}

pub(crate) fn read_approval(
    options: approval_choices::PromptOptions,
) -> io::Result<Option<String>> {
    read_reply(None, Some(EditorTiming::Approval(options, None)))
}

pub(crate) fn read_directory(cwd: &Path) -> io::Result<Option<String>> {
    read_reply(
        Some(EditorWorkspace {
            cwd,
            ide: None,
            permissions: None,
            launch_roots: &[],
            respect_gitignore: false,
            external_editor_reference: None,
            file_suggestion: None,
        }),
        None,
    )
}

fn read_reply(
    workspace: Option<EditorWorkspace<'_>>,
    timing: Option<EditorTiming<'_>>,
) -> io::Result<Option<String>> {
    Ok(read_editor(
        &mut Editor::default(),
        PromptMode::Reply,
        None,
        (&[], None, false),
        workspace,
        None,
        timing,
    )?
    .map(|input| match input {
        EditorInput::Draft(draft, _) => draft.text,
        EditorInput::Command(_) => unreachable!("reply input does not run chat commands"),
        EditorInput::CyclePermissions => {
            unreachable!("permission mode changes require the task composer")
        }
        EditorInput::Thinking => unreachable!("thinking control requires the task composer"),
        EditorInput::Agents => unreachable!("agent view requires the task composer"),
        EditorInput::TeamPanel => unreachable!("the team panel requires the task composer"),
        EditorInput::ToggleChecklist => unreachable!("the checklist requires the task composer"),
        EditorInput::Transcript => unreachable!("transcript requires the task composer"),
        EditorInput::Recap(_) => unreachable!("automatic recap requires the task composer"),
        EditorInput::Background => unreachable!("background activity requires the task composer"),
        EditorInput::FileNotice => unreachable!("file notices require the task composer"),
        EditorInput::DeadlineElapsed => unreachable!("untimed reply"),
        EditorInput::Rewind => unreachable!("rewind requires the task composer"),
    }))
}

pub(crate) async fn read_terminal_reply(rich: bool) -> io::Result<Option<String>> {
    Ok(read_terminal_reply_with_escape(rich).await?.value())
}

pub(crate) async fn read_terminal_approval(
    rich: bool,
    options: approval_choices::PromptOptions,
) -> io::Result<Option<String>> {
    if !rich {
        let reply = read_terminal_reply(false).await?;
        if let Some(reply) = reply.as_deref() {
            approval_choices::record_typed_reply(reply);
        }
        return Ok(reply);
    }
    Ok(read_prefilled_reply_with_escape("", Some(options))
        .await?
        .value())
}

pub(crate) async fn confirm_peer_delivery(
    preview: &str,
    rich: bool,
    deadline: Option<tokio::time::Instant>,
) -> io::Result<Option<bool>> {
    with_async_dialog(async {
        if deadline.is_some_and(|deadline| deadline <= tokio::time::Instant::now()) {
            return Ok(None);
        }
        eprintln!(
            "{}\r\nAllow this peer message? Type yes to allow or no to discard.",
            safe_text(preview)
        );
        let read = read_terminal_approval(
            rich,
            approval_choices::PromptOptions {
                buttons: approval_choices::Options::Standard,
                comments: false,
            },
        );
        let answer = match deadline {
            Some(deadline) => match tokio::time::timeout_at(deadline, read).await {
                Ok(answer) => answer?,
                Err(_) => return Ok(None),
            },
            None => read.await?,
        };
        Ok(Some(matches!(
            answer.as_deref().map(str::trim),
            Some("yes" | "y")
        )))
    })
    .await
}

pub(crate) enum DialogReply<T> {
    Accepted(T),
    Escaped,
    Cancelled,
}

impl<T> DialogReply<T> {
    pub(super) fn value(self) -> Option<T> {
        match self {
            Self::Accepted(value) => Some(value),
            Self::Escaped | Self::Cancelled => None,
        }
    }
}

pub(crate) async fn read_terminal_reply_with_escape(rich: bool) -> io::Result<DialogReply<String>> {
    if !rich {
        return read_plain_reply_with_escape(None).await;
    }
    read_prefilled_reply_with_escape("", None).await
}

pub(super) async fn read_prefilled_reply(prefill: &str) -> io::Result<Option<String>> {
    Ok(read_prefilled_reply_with_escape(prefill, None)
        .await?
        .value())
}

async fn read_prefilled_reply_with_escape(
    prefill: &str,
    approval: Option<approval_choices::PromptOptions>,
) -> io::Result<DialogReply<String>> {
    let mut terminal = Prompt::enter()?;
    if let Some(options) = approval {
        terminal.enable_approval(options, false)?;
    }
    let mut editor = Editor::default();
    editor.replace_text(prefill);
    let interrupt = active_interrupt();
    loop {
        let layout = terminal.draw(&editor, PromptMode::Reply, None, &[])?;
        let event = read_dialog_event(interrupt.as_ref()).await?;
        if let Some(event) = &event {
            match terminal.approval_input(event, &mut editor) {
                approval_choices::Input::Pass => {}
                approval_choices::Input::Redraw => continue,
                approval_choices::Input::Answer(answer) => {
                    if interrupt
                        .as_ref()
                        .is_some_and(|interrupt| interrupt.requested())
                    {
                        return Ok(DialogReply::Cancelled);
                    }
                    return Ok(DialogReply::Accepted(answer.submit().to_owned()));
                }
            }
        }
        match event {
            None => return Ok(DialogReply::Cancelled),
            Some(Event::Paste(text)) => editor.insert_paste(&text),
            Some(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                if key.code == KeyCode::Esc {
                    return Ok(DialogReply::Escaped);
                }
                if cancels_dialog(key, interrupt.as_ref()) {
                    return Ok(DialogReply::Cancelled);
                }
                match edit_reply_key(&mut editor, key, &layout) {
                    Action::Continue => (),
                    Action::Submit => {
                        let reply = editor.take();
                        if approval.is_some() {
                            approval_choices::record_typed_reply(&reply);
                        }
                        return Ok(DialogReply::Accepted(reply));
                    }
                    Action::Exit => return Ok(DialogReply::Cancelled),
                }
            }
            _ => (),
        }
    }
}

pub(super) async fn read_plain_reply(
    question: Option<(&str, &crate::settings::VimPreferences)>,
) -> io::Result<Option<String>> {
    Ok(read_plain_reply_with_escape(question).await?.value())
}

async fn read_plain_reply_with_escape(
    question: Option<(&str, &crate::settings::VimPreferences)>,
) -> io::Result<DialogReply<String>> {
    use keybindings::{ChatInput, ChatKey, KeyContext};

    let open = || {
        if question.is_some() {
            InputMode::enter_draft(true)
        } else {
            InputMode::enter_mode(io::stderr().is_terminal().then_some(true))
        }
    };
    let mut mode = open()?;
    let mut input = plain::Input::default();
    if let Some((prompt, vim)) = question {
        input.sync_vim(vim);
        eprint!("{prompt}");
        io::stderr().flush()?;
    }
    let mut chat = question.map(|_| ChatInput::default());
    let interrupt = active_interrupt();
    let response = loop {
        let Some(mut event) = read_dialog_event(interrupt.as_ref()).await? else {
            break DialogReply::Cancelled;
        };
        if let Event::Key(key) = &mut event
            && key.kind != KeyEventKind::Release
        {
            let Some(mapped) = input.vim_reply_key(*key)? else {
                if let Some(chat) = &mut chat {
                    chat.chord.cancel();
                }
                continue;
            };
            *key = mapped;
            if mapped.code == KeyCode::Esc {
                break DialogReply::Escaped;
            }
            if cancels_dialog(mapped, interrupt.as_ref()) {
                break DialogReply::Cancelled;
            }
            if let Some(chat) = &mut chat {
                let (binding, notice) = chat.accept_in(mapped, KeyContext::ExternalEditor);
                if let Some(notice) = notice {
                    eprint!("\r\n{}\r\n", safe_text(&notice));
                    input.echo_draft("Answer: ")?;
                }
                match binding {
                    ChatKey::Waiting | ChatKey::Canceled => continue,
                    ChatKey::ExternalEditor => {
                        drop(mode);
                        input.edit_external_draft(None);
                        mode = open()?;
                        input.echo_draft("Answer: ")?;
                        continue;
                    }
                    _ => {}
                }
            }
        }
        match input.edit_reply(event)? {
            Action::Continue => (),
            Action::Submit => break DialogReply::Accepted(input.take()),
            Action::Exit => break DialogReply::Cancelled,
        }
    };
    eprint!("\r\n");
    Ok(response)
}

pub(crate) fn read_terminal_line(stdin: &io::Stdin, line: &mut String) -> io::Result<usize> {
    read_terminal_line_with_prompt(stdin, line, None)
}

pub(super) fn read_dialog_line(prompt: &str) -> io::Result<Option<String>> {
    let mut line = String::new();
    Ok(
        (read_terminal_line_with_prompt(&io::stdin(), &mut line, Some(prompt))? != 0)
            .then_some(line),
    )
}

fn read_terminal_line_with_prompt(
    stdin: &io::Stdin,
    line: &mut String,
    prompt: Option<&str>,
) -> io::Result<usize> {
    let raw = stdin.is_terminal()
        && (prompt.is_some()
            || event::probe_requested()
            || screen_reader::enabled()
            || plain::Composer::available());
    let _mode = raw
        .then(|| InputMode::enter_with_output(true))
        .transpose()?;
    if let Some(prompt) = prompt {
        eprint!("{prompt}");
        io::stderr().flush()?;
    }
    if !raw {
        return stdin.read_line(line);
    }
    let mut input = plain::Input::default();
    let interrupt = active_interrupt();
    loop {
        let event = event::read()?;
        working::record_input(&event);
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
            && cancels_dialog(key, interrupt.as_ref())
        {
            eprint!("\r\n");
            return Ok(0);
        }
        let eof = matches!(event, Event::Key(key) if key.code == KeyCode::Char('d') && key.modifiers.contains(KeyModifiers::CONTROL));
        match input.edit_reply(event)? {
            Action::Continue => (),
            Action::Submit => {
                let mut reply = input.take();
                if !eof {
                    reply.push('\n');
                }
                line.push_str(&reply);
                eprint!("\r\n");
                return Ok(reply.len());
            }
            Action::Exit => {
                eprint!("\r\n");
                return Ok(0);
            }
        }
    }
}

pub(crate) async fn read_mcp_authorization(deferrable: bool) -> io::Result<DialogReply<()>> {
    let _mode = InputMode::enter_with_output(true)?;
    let escape = if deferrable {
        "answers later"
    } else {
        "cancels"
    };
    eprint!("Waiting for MCP URL authorization. Enter retries now · Esc {escape}\r\n");
    execute!(io::stderr(), EndSynchronizedUpdate)?;
    let interrupt = active_interrupt();
    while let Some(event) = read_dialog_event(interrupt.as_ref()).await? {
        if let Event::Key(key) = event
            && key.kind != KeyEventKind::Release
        {
            if key.code == KeyCode::Esc {
                return Ok(DialogReply::Escaped);
            }
            if cancels_dialog(key, interrupt.as_ref()) {
                return Ok(DialogReply::Cancelled);
            }
            if key.code == KeyCode::Enter {
                return Ok(DialogReply::Accepted(()));
            }
        }
    }
    Ok(DialogReply::Cancelled)
}

pub(super) fn cancels_dialog(key: KeyEvent, interrupt: Option<&noa_code_agent::Interrupt>) -> bool {
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if let Some(signal) = interrupt {
            signal.request();
        }
        return true;
    }
    key.code == KeyCode::Esc
}

pub(crate) async fn read_dialog_event(
    interrupt: Option<&noa_code_agent::Interrupt>,
) -> io::Result<Option<Event>> {
    loop {
        if interrupt.is_some_and(|signal| signal.requested()) {
            return Ok(None);
        }
        if event::poll(Duration::ZERO)? {
            let event = event::read()?;
            working::record_input(&event);
            return Ok(Some(event));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub(crate) fn read_timed_approval(
    timeout: Duration,
    countdown: ApprovalCountdown,
    options: approval_choices::PromptOptions,
) -> io::Result<Option<bool>> {
    let answer = read_editor(
        &mut Editor::default(),
        PromptMode::Reply,
        None,
        (&[], None, false),
        None,
        None,
        Some(EditorTiming::Approval(
            options,
            Some((Instant::now() + timeout, countdown)),
        )),
    )?;
    Ok(match answer {
        Some(EditorInput::Draft(draft, _)) => Some(draft.text.trim() == "yes"),
        Some(EditorInput::DeadlineElapsed) => None,
        None => Some(false),
        _ => unreachable!("approval reply cannot send task composer input"),
    })
}
