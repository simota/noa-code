use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crossterm::style::Color;
use noa_code_noa::{AgentState, Reporter};
use noa_code_tools::{Approval, ApprovalCountdown, ApprovalRequest};
use serde_json::Value;

use crate::plugin_reload::plugin_menu;
use crate::{mcp, tui};

#[cfg(test)]
mod tests;

pub(crate) fn approver(rich: bool) -> Approval {
    if rich {
        approve_action_tui
    } else {
        approve_action
    }
}

pub(crate) fn approve_action(request: ApprovalRequest<'_>) -> bool {
    let _pause = tui::plain::pause();
    approval_prompt(request, false)
}

pub(crate) fn approve_action_tui(request: ApprovalRequest<'_>) -> bool {
    tui::with_dialog(|| approval_prompt(request, true))
}

fn approval_prompt(request: ApprovalRequest<'_>, rich: bool) -> bool {
    let preview = tui::approval_choices::take_preview();
    if let Some(preview) = preview.as_ref().filter(|_| !rich) {
        tui::show_edit_diff(Path::new(&preview.path), &preview.diff, false);
    }
    let stdin = std::io::stdin();
    if !stdin.is_terminal() || !std::io::stderr().is_terminal() {
        return false;
    }
    let permission_notice = tui::permission_notifications::begin();
    let options = match request {
        ApprovalRequest::BashWithAuto { .. } => tui::approval_choices::Options::BashAuto,
        ApprovalRequest::McpSkill {
            remember: Some(_), ..
        } => tui::approval_choices::Options::McpVersion,
        _ => tui::approval_choices::Options::Standard,
    };
    let options = tui::approval_choices::PromptOptions {
        buttons: options,
        comments: rich
            && !matches!(request, ApprovalRequest::McpSkill { .. })
            && tui::approval_choices::comments_enabled(),
    };
    let reply = || {
        if let Some(reply) = mcp::channels::permission::terminal_reply(rich, options) {
            return reply;
        }
        if rich {
            return tui::read_approval(options);
        }
        let reply = if permission_notice.is_some() || tui::permission_notifications::queued() {
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(tui::read_terminal_reply(false))
            })
        } else {
            terminal_reply(&stdin, false)
        };
        if let Ok(Some(reply)) = &reply {
            tui::approval_choices::record_typed_reply(reply);
        }
        reply
    };
    let reply = || {
        let reply = reply();
        if reply.is_ok() {
            tui::approval_choices::record_answered();
        }
        reply
    };
    let mut reporter = Reporter::from_env();
    if rich {
        let _ = write!(io::stderr().lock(), "\r\n");
        dialog_label(approval_heading(&request), Color::Yellow);
        let subject = approval_subject(&request, preview.as_ref());
        tui::approval_choices::set_subject(subject.last());
        tui::show_approval_request(
            &subject,
            preview.as_ref().map(|preview| preview.diff.as_str()),
        );
    } else if tui::screen_reader::enabled() {
        eprintln!("\x07Permission Required:");
    }
    let plain = !rich;
    let declined = approval_declined_note(&request);
    match request {
        ApprovalRequest::Command(command) => {
            reporter.report(AgentState::Permission(
                "Re-run a command outside the sandbox",
            ));
            if plain {
                eprintln!("Sandbox permission denied. The command may have partially run.");
                eprintln!("Re-run outside the sandbox? {command:?}");
            }
        }
        ApprovalRequest::ProtectedPath(path) => {
            reporter.report(AgentState::Permission("Change a protected file"));
            if plain {
                eprintln!("Allow a change to the protected file {path:?}?");
            }
        }
        ApprovalRequest::Tool { name, target } => {
            reporter.report(AgentState::Permission(name));
            if plain {
                eprintln!("Allow {name} {target:?}?");
            }
        }
        ApprovalRequest::McpSkill { target, remember } => {
            reporter.report(AgentState::Permission("MCP skill"));
            if plain {
                let target = tui::safe_text(target);
                eprintln!("Allow MCP skill {target:?}?");
                if remember.is_some() {
                    eprint!("Type yes to allow once, or version to allow this version: ");
                } else {
                    eprint!("Type yes to approve: ");
                }
            }
            let approved = reply().is_ok_and(|reply| match reply.as_deref().map(str::trim) {
                Some("yes") => true,
                Some("y") if tui::screen_reader::enabled() => true,
                Some("version") if remember.is_some() => {
                    remember
                        .expect("version option")
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    true
                }
                _ => false,
            });
            reporter.report(AgentState::Working("Running task"));
            return approved;
        }
        ApprovalRequest::CriticalRemoval {
            command,
            reason,
            approval,
        } => {
            reporter.report(AgentState::Permission("Critical path removal"));
            if plain {
                eprint!("{}\nAllow Bash {command:?}?\n", tui::safe_text(reason));
            }
            if approval != noa_code_tools::RemovalApproval::Prompt {
                if plain {
                    eprintln!("Type yes to approve. Press any key to keep the prompt open.");
                }
                let reply = tui::read_timed_approval(
                    std::time::Duration::from_secs(120),
                    ApprovalCountdown::CriticalRemoval,
                    options,
                );
                if let Ok(Some(_)) = reply {
                    tui::approval_choices::record_answered();
                }
                approval_outcome(reply.as_ref().ok().copied().flatten(), declined, rich);
                reporter.report(AgentState::Working("Running task"));
                return matches!(reply, Ok(Some(true)));
            }
        }
        ApprovalRequest::BashWithAuto {
            command,
            switch_to_auto,
        } => {
            reporter.report(AgentState::Permission("Bash"));
            if plain {
                eprintln!("Allow Bash {command:?}?");
                eprintln!(
                    "Type yes to run once, or auto to run and enable Auto mode. Anything else declines."
                );
            }
            let approved = reply().is_ok_and(|reply| match reply.as_deref().map(str::trim) {
                Some("yes") => true,
                Some("y") if tui::screen_reader::enabled() => true,
                Some("auto") => {
                    switch_to_auto.store(true, std::sync::atomic::Ordering::Relaxed);
                    true
                }
                _ => false,
            });
            approval_outcome(Some(approved), declined, rich);
            reporter.report(AgentState::Working("Running task"));
            return approved;
        }
        ApprovalRequest::TimedTool {
            target,
            timed_out,
            countdown,
        } => {
            let (state, keys) = match countdown {
                ApprovalCountdown::AutoReview => ("Auto mode approval", "Up or Down"),
                ApprovalCountdown::CriticalRemoval => ("Critical path removal", "any key"),
            };
            reporter.report(AgentState::Permission(state));
            if plain {
                eprintln!("Allow tool call {target:?}?");
                eprintln!("Type yes to approve. Press {keys} to keep the prompt open.");
            }
            let reply =
                tui::read_timed_approval(std::time::Duration::from_secs(120), countdown, options);
            if let Ok(Some(_)) = reply {
                tui::approval_choices::record_answered();
            }
            approval_outcome(reply.as_ref().ok().copied().flatten(), declined, rich);
            reporter.report(AgentState::Working("Running task"));
            return match reply {
                Ok(Some(approved)) => approved,
                Ok(None) => {
                    timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
                    false
                }
                Err(_) => false,
            };
        }
    }
    if plain && tui::screen_reader::enabled() {
        eprint!("Allow this action? (y/n): ");
    } else if plain {
        eprint!("Type yes to approve: ");
    }
    let approved = reply().is_ok_and(|reply| {
        reply.is_some_and(|reply| {
            let reply = reply.trim();
            reply == "yes"
                || (tui::screen_reader::enabled()
                    && (reply.eq_ignore_ascii_case("y") || reply.eq_ignore_ascii_case("yes")))
        })
    });
    approval_outcome(Some(approved), declined, rich);
    reporter.report(AgentState::Working("Running task"));
    approved
}

fn approval_declined_note(request: &ApprovalRequest<'_>) -> &'static str {
    match request {
        ApprovalRequest::Command(_) => "The command was not re-run.",
        ApprovalRequest::BashWithAuto { .. } => "The command was not run.",
        ApprovalRequest::ProtectedPath(_) => "The file was not changed.",
        ApprovalRequest::Tool { name, .. } if SUGGESTED_CHANGES.contains(name) => {
            "Nothing was changed."
        }
        _ => "The tool call was not run.",
    }
}

fn approval_subject(
    request: &ApprovalRequest<'_>,
    preview: Option<&tui::approval_choices::EditPreview>,
) -> Vec<String> {
    let edit = preview.map(|preview| format!("{} {}", preview.action, preview.path));
    let target_lines = |target: &str| {
        let mut lines: Vec<String> = target.lines().map(str::to_owned).collect();
        if let (Some(edit), Some(last)) = (&edit, lines.last_mut()) {
            last.clone_from(edit);
        }
        lines
    };
    match request {
        ApprovalRequest::Command(command) => vec![
            "Sandbox permission denied. The command may have partially run.".to_owned(),
            format!("Re-run outside the sandbox: {command}"),
        ],
        ApprovalRequest::ProtectedPath(path) => vec![format!(
            "Change the protected file {}",
            preview.map_or_else(
                || path.display().to_string(),
                |preview| preview.path.clone()
            )
        )],
        ApprovalRequest::Tool { target, .. } | ApprovalRequest::TimedTool { target, .. } => {
            target_lines(target)
        }
        ApprovalRequest::McpSkill { target, .. } => vec![format!("MCP skill {target}")],
        ApprovalRequest::CriticalRemoval {
            command, reason, ..
        } => reason
            .lines()
            .map(str::to_owned)
            .chain([format!("Bash {command}")])
            .collect(),
        ApprovalRequest::BashWithAuto { command, .. } => vec![format!("Bash {command}")],
    }
}

fn approval_outcome(approved: Option<bool>, declined: &str, rich: bool) {
    if !rich {
        return;
    }
    let mut stderr = io::stderr().lock();
    let (heading, color, note) = match approved {
        Some(true) => ("Approved", Color::Green, ""),
        Some(false) => ("Declined", Color::Red, declined),
        None => (
            "Declined",
            Color::Red,
            "No answer before the prompt closed.",
        ),
    };
    let _ = tui::label(&mut stderr, heading, color);
    if note.is_empty() {
        let _ = write!(stderr, "\r\n");
    } else {
        let _ = write!(stderr, "  {note}\r\n");
    }
}

pub(crate) fn ask_user(question: &str) -> Result<String, String> {
    let _pause = tui::plain::pause();
    question_prompt(question, false)
}

pub(crate) fn ask_user_tui(question: &str) -> Result<String, String> {
    tui::with_dialog(|| question_prompt(question, true))
}

fn question_prompt(question: &str, rich: bool) -> Result<String, String> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() || !std::io::stderr().is_terminal() {
        return Err("this task has no interactive terminal for questions".into());
    }
    let question: String = question
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let mut reporter = Reporter::from_env();
    reporter.report(AgentState::Question(&question));
    if rich {
        dialog_label("Question", Color::Cyan);
        tui::show_approval_request(std::slice::from_ref(&question), None);
    } else if tui::screen_reader::enabled() {
        eprint!("\x07Question: {question}\nAnswer: ");
    } else {
        eprint!("\n{question}\nAnswer: ");
    }
    let read = terminal_reply(&stdin, rich);
    reporter.report(AgentState::Working("Continuing after question"));
    match read {
        Ok(None) => Err("input closed before an answer".into()),
        Ok(Some(answer)) if answer.trim().is_empty() => Err("no answer given".into()),
        Ok(Some(answer)) => Ok(answer.trim().to_owned()),
        Err(error) => Err(format!("cannot read answer: {error}")),
    }
}

pub(crate) fn terminal_reply(stdin: &io::Stdin, rich: bool) -> io::Result<Option<String>> {
    if rich {
        return tui::read_dialog();
    }
    let mut reply = String::new();
    Ok((tui::read_terminal_line(stdin, &mut reply)? != 0).then_some(reply))
}

pub(crate) fn plugin_option_reply(field: &Value, rich: bool) -> Result<Option<Value>, String> {
    let title = tui::safe_text(field["title"].as_str().expect("validated option title"));
    let description = tui::safe_text(
        field["description"]
            .as_str()
            .expect("validated option description"),
    );
    let heading = format!("{title} · {description}");
    if let Some(choices) = field["options"].as_array() {
        let labels: Vec<_> = choices.iter().filter_map(Value::as_str).collect();
        return plugin_menu(&heading, &labels, 0, rich)
            .map(|index| index.map(|index| choices[index].clone()))
            .map_err(|error| error.to_string());
    }
    if field["type"] == "boolean" {
        return plugin_menu(&heading, &["On", "Off"], 0, rich)
            .map(|index| index.map(|index| Value::Bool(index == 0)))
            .map_err(|error| error.to_string());
    }
    let prompt = if field["multiple"] == true {
        "Enter a JSON array of strings"
    } else if field["type"] == "number" {
        "Enter a number"
    } else {
        "Enter a value"
    };
    eprint!("{heading}\n{prompt}. Plugin option value (Enter keeps current): ");
    io::stderr().flush().map_err(|error| error.to_string())?;
    let reply = terminal_reply(&io::stdin(), rich).map_err(|error| error.to_string())?;
    let Some(reply) = reply
        .as_deref()
        .map(|reply| reply.trim_end_matches(['\r', '\n']))
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    if field["multiple"] == true || field["type"] == "number" {
        serde_json::from_str(reply)
            .map(Some)
            .map_err(|_| "Invalid option value".into())
    } else {
        Ok(Some(Value::String(reply.into())))
    }
}

fn dialog_label(heading: &str, color: Color) {
    let mut stderr = io::stderr().lock();
    let _ = tui::label(&mut stderr, heading, color);
    let _ = write!(stderr, "\r\n");
}

const SUGGESTED_CHANGES: &[&str] = &[
    "permission default",
    "read-only permission",
    "settings repair",
    "instruction repair",
    "usage recommendation",
];

fn approval_heading(request: &ApprovalRequest<'_>) -> &'static str {
    match request {
        ApprovalRequest::Tool { name, .. } if SUGGESTED_CHANGES.contains(name) => {
            "Suggested change · optional"
        }
        _ => "Approval required",
    }
}
