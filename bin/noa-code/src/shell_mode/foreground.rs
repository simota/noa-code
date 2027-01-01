use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use noa_code_agent::{MessageLog, TaskInput};
use noa_code_core::{
    Block, Message, Role, StopReason, Tool, ToolContext, ToolDisposition, ToolOutput,
};
use noa_code_tools::hooks::{
    ShellDirectory, ShellOutput, with_background_bash_runner, with_shell_directory,
    with_shell_output, with_tool_approval,
};
use noa_code_tools::{Bash, ReadState, with_read_state};
use serde_json::json;

use super::directory::ForegroundDirectory;
use super::{BackgroundKey, Capture, Display, process};
use crate::background_tasks::Tasks;
use crate::runtime::TurnInterrupt;
use crate::sdk_hooks::MainShell;
use crate::sessions::ConversationState;
use crate::tui;
use noa_code_core::markup::escape_text;

pub(crate) async fn run(
    command: &str,
    tool: Option<Bash>,
    context: &ToolContext,
    shell: MainShell,
    (state, read_state): (&mut ConversationState, ReadState),
    mut composer: Option<&mut tui::Composer>,
    (respond_to_bash, background): (bool, Option<&Tasks>),
) -> io::Result<bool> {
    if command.is_empty() {
        println!("Enter a Bash command after !.");
        return Ok(false);
    }
    if state.history.1 == Some(StopReason::ToolUse)
        || state
            .history
            .1
            .as_ref()
            .is_some_and(noa_code_agent::is_deferred)
    {
        eprintln!("Finish pending tool results before running a shell command.");
        return Ok(false);
    }
    let Some(tool) = tool.filter(|tool| tool.available()) else {
        eprintln!("Bash is unavailable with the active tool permissions.");
        return Ok(false);
    };
    let prompt = format!("! {command}");
    let live = composer
        .as_deref()
        .and_then(|composer| composer.live_shell_transcript(state, &prompt));
    if live.is_none() {
        let mut out = io::stdout().lock();
        tui::write_message_text(&mut out, &tui::safe_text(&prompt), true)?;
        writeln!(out)?;
    }
    let listener = Display::new(
        composer.is_some(),
        live.as_ref().map(|(_, shell)| shell.clone()),
    );
    let backgrounded = Arc::new(AtomicBool::new(false));
    let capture = match background.map(|_| Capture::new()).transpose() {
        Ok(capture) => capture.map(Arc::new),
        Err(error) => {
            eprintln!("Cannot prepare background Bash output: {error}");
            None
        }
    };
    let background = background.filter(|_| capture.is_some());
    let runner = capture
        .as_ref()
        .filter(|_| composer.is_some())
        .map(|capture| {
            Arc::new(process::Runner::displaying(
                capture.clone(),
                listener.clone(),
            ))
        });
    let output = shell_output(&listener, &backgrounded, capture.clone());
    let interrupt = if io::stdin().is_terminal() {
        TurnInterrupt::start()?
    } else {
        TurnInterrupt::protocol()
    };
    let token = interrupt.token().clone();
    let key = BackgroundKey::default();
    let detach = key.activate();
    let mut work = Box::pin({
        let token = token.clone();
        let read_state = read_state.clone();
        let runner = runner.clone();
        let input = json!({"command":command});
        let context = ToolContext {
            cwd: context.cwd.clone(),
        };
        let shell = ForegroundDirectory {
            initial: shell.current(),
            shell: Arc::new(shell),
            backgrounded: backgrounded.clone(),
        };
        async move {
            let call = with_shell_directory(
                Some(Arc::new(shell)),
                with_shell_output(output, async {
                    if let Some(powershell) = tool.default_powershell() {
                        with_tool_approval("PowerShell".into(), powershell.run(input, &context))
                            .await
                    } else {
                        with_tool_approval("bash".into(), tool.run(input, &context)).await
                    }
                }),
            );
            with_read_state(
                Some(read_state),
                token.until(async {
                    match runner {
                        Some(runner) => with_background_bash_runner(runner, call).await,
                        None => call.await,
                    }
                }),
            )
            .await
        }
    });
    let result = tui::while_working_with_side(
        composer.as_deref_mut(),
        live.is_none().then_some(&listener.response_line),
        Box::pin(detach.interrupt.until(&mut work)),
        None,
        None,
        live.as_ref().map(|(transcript, _)| transcript),
        background.map(|_| &key),
    )
    .await?;
    drop(interrupt);
    listener.finish()?;
    let result = result.flatten();
    if result.as_ref().is_some_and(|output| !output.is_error)
        && let Some(composer) = composer.as_deref()
    {
        composer.refresh_branch_after(command);
    }
    let respond = respond_to_bash
        && state.history.1 != Some(StopReason::ContextExceeded)
        && result
            .as_ref()
            .is_some_and(|output| output.disposition != ToolDisposition::Rejected);
    let mut detached = None;
    let mut terminal_notice = None;
    let (stdout, stderr) = match result {
        Some(output) => output_text(output, live.is_none())?,
        None => {
            detached = detach
                .interrupt
                .requested()
                .then(|| capture.as_ref().expect("background output capture"));
            let (stdout, stderr, notice) =
                stopped_output(detached, &backgrounded, &listener, live.is_none())?;
            terminal_notice = notice;
            (stdout, stderr)
        }
    };
    record_command(
        state,
        &read_state,
        (command, &prompt),
        (&stdout, &stderr),
        respond,
    )?;
    if let Some(capture) = detached {
        capture.keep.store(true, Ordering::Release);
        let tasks = background.expect("background shortcut enabled");
        let finish = async move {
            work.await
                .unwrap_or_else(|| ToolOutput::error("Shell command stopped."))
        };
        capture.adopt_background(
            tasks,
            command.to_owned(),
            token,
            respond_to_bash,
            runner,
            finish,
        );
    }
    if let Some(composer) = composer {
        if let Some(notice) = terminal_notice {
            composer.show_startup_notice(tui::safe_text(&notice));
        }
        composer.remember_shell(command, prompt);
    }
    Ok(respond)
}

fn shell_output(
    listener: &Display,
    backgrounded: &Arc<AtomicBool>,
    capture: Option<Arc<Capture>>,
) -> ShellOutput {
    let display = listener.clone();
    let detached = backgrounded.clone();
    ShellOutput::new(
        move |chunk: &str| {
            if let Some(capture) = &capture {
                capture.write(chunk)?;
            }
            if detached.load(Ordering::Acquire) {
                return Ok(());
            }
            display.write(chunk)
        },
        backgrounded.clone(),
    )
}

fn stopped_output(
    detached: Option<&Arc<Capture>>,
    backgrounded: &AtomicBool,
    listener: &Display,
    print: bool,
) -> io::Result<(String, String, Option<String>)> {
    let Some(capture) = detached else {
        let mut terminal_notice = None;
        if print {
            writeln!(io::stdout(), "Shell command interrupted.")?;
        } else {
            terminal_notice = Some("Shell command interrupted.".into());
        }
        return Ok((
            listener.partial_output(),
            "Shell command interrupted.".into(),
            terminal_notice,
        ));
    };
    backgrounded.store(true, Ordering::Release);
    let notice = format!(
        "Bash running in background as {}. Output: {}",
        capture.id,
        capture.path.display(),
    );
    let partial = listener.partial_output();
    let stdout = if partial.is_empty() {
        notice.clone()
    } else {
        format!("{notice}\n{partial}")
    };
    if print {
        writeln!(io::stdout(), "{}", tui::safe_text(&notice))?;
        Ok((stdout, String::new(), None))
    } else {
        Ok((stdout, String::new(), Some(notice)))
    }
}

fn record_command(
    state: &mut ConversationState,
    read_state: &ReadState,
    (command, prompt): (&str, &str),
    (stdout, stderr): (&str, &str),
    respond: bool,
) -> io::Result<()> {
    let message = Message {
        role: Role::User,
        blocks: vec![
            Block::Text(format!("<bash-input>{}</bash-input>", escape_text(command))),
            Block::Text(format!(
                "<bash-stdout>{}</bash-stdout><bash-stderr>{}</bash-stderr>",
                escape_text(stdout),
                escape_text(stderr),
            )),
        ],
    };
    let stop = if respond {
        StopReason::Continue
    } else {
        state.history.1.clone().unwrap_or(StopReason::EndTurn)
    };
    state.journal.set_review_baseline(None);
    state.journal.set_next_task(Some(TaskInput {
        text: prompt.to_owned(),
        findings: None,
        handoff: None,
        checkpoint: None,
        message_uuid: None,
        turn_effort: None,
        invoked_skills: Vec::new(),
    }));
    state.journal.append(&message, Some(&stop))?;
    state.history.0.push(message);
    state.history.1 = Some(stop);
    state.journal.record_file_reads(read_state.snapshot()?)?;
    Ok(())
}

fn output_text(output: ToolOutput, print: bool) -> io::Result<(String, String)> {
    if let ToolDisposition::Completed(Some(response)) = output.disposition {
        let stdout = response["stdout"].as_str().unwrap_or_default();
        let mut stderr = response["stderr"].as_str().unwrap_or_default().to_owned();
        let error = output.is_error.then(|| {
            response["exitCode"].as_i64().map_or_else(
                || output.content.lines().next().unwrap_or_default().to_owned(),
                |code| format!("Exit code {code}"),
            )
        });
        for diagnostic in error
            .as_deref()
            .into_iter()
            .chain(response["directoryError"].as_str())
        {
            if print {
                writeln!(io::stdout(), "{}", tui::safe_text(diagnostic))?;
            }
            if !stderr.is_empty() && !stderr.ends_with('\n') {
                stderr.push('\n');
            }
            stderr.push_str(diagnostic);
        }
        return Ok((stdout.to_owned(), stderr));
    }
    if print {
        writeln!(io::stdout(), "{}", tui::safe_text(&output.content))?;
    }
    Ok((String::new(), output.content))
}
