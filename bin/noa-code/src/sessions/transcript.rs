use std::collections::HashMap;
use std::fmt::Write as _;

use noa_code_agent::{GoalEvaluation, SavedSession, SessionConfig, TaskInput};
use noa_code_core::{Block, Message, Role};
use serde_json::Value;

use super::{Text, classify, status, with_task_inputs};
use crate::tui::safe_text;

const RESULT_LINES: usize = 40;
const RESULT_CHARS: usize = 4_000;

fn fence(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for ch in text.chars() {
        run = if ch == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    "`".repeat(longest.max(2) + 1)
}

fn code_block(out: &mut String, text: &str) {
    let fence = fence(text);
    let _ = writeln!(out, "{fence}text\n{}\n{fence}\n", text.trim_end());
}

pub(crate) fn shorten(text: &str) -> String {
    let lines = text.lines().count();
    let mut kept = text
        .lines()
        .take(RESULT_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    if kept.chars().count() > RESULT_CHARS {
        kept = kept.chars().take(RESULT_CHARS).collect();
    }
    if kept.len() < text.trim_end().len() {
        let _ = write!(
            kept,
            "\n… {} of {lines} lines shown",
            kept.lines().count().min(lines)
        );
    }
    kept
}

fn write_task(out: &mut String, tasks: &mut usize, text: &str, findings: Option<&str>) {
    *tasks += 1;
    let _ = writeln!(out, "## Task {tasks}\n\n{}\n", safe_text(text.trim()));
    if let Some(findings) = findings {
        out.push_str("### Review findings sent with this task\n\n");
        code_block(out, &safe_text(findings));
    }
}

fn tool_input(input: &Value) -> String {
    ["command", "path", "pattern", "task"]
        .iter()
        .find_map(|key| input[key].as_str())
        .map_or_else(
            || serde_json::to_string_pretty(input).unwrap_or_default(),
            str::to_owned,
        )
}

fn header(config: &SessionConfig, status: &str) -> String {
    let mut out = String::from("# noa-code transcript\n\n");
    let _ = writeln!(
        out,
        "- Working directory: `{}`",
        safe_text(&config.cwd.display().to_string())
    );
    let _ = writeln!(
        out,
        "- Model: {} / {} (effort {})",
        safe_text(&config.provider),
        safe_text(&config.model),
        safe_text(&config.effort)
    );
    let _ = writeln!(out, "- Permissions: {}", safe_text(&config.permissions));
    let _ = writeln!(out, "- Status: {status}\n");
    out
}

fn write_block<'a>(
    out: &mut String,
    tasks: &mut usize,
    calls: &mut HashMap<&'a str, &'a str>,
    role: Role,
    block: &'a Block,
    has_input: bool,
) {
    if role == Role::User
        && let Block::Text(text) = block
        && let Some((stdout, stderr)) = crate::shell_mode::output_blocks(text)
    {
        out.push_str("### Shell output\n\n");
        let output = noa_code_core::markup::unescape(&format!("{stdout}{stderr}"));
        code_block(out, &shorten(&safe_text(&output)));
        return;
    }
    match (role, block) {
        (Role::User, Block::Text(text)) if !has_input => write_user_text(out, tasks, text),
        (Role::User, Block::Image(image)) => {
            let _ = writeln!(out, "_Image attachment ({})._\n", image.media_type());
        }
        (Role::User, Block::Pdf(pdf)) => {
            let _ = writeln!(out, "_PDF attachment ({})._\n", safe_text(&pdf.filename));
        }
        (Role::Assistant, Block::Text(text)) if !text.trim().is_empty() => {
            let _ = writeln!(out, "### Assistant\n\n{}\n", safe_text(text.trim()));
        }
        (_, Block::ToolCall { id, name, input }) => {
            calls.insert(id.as_str(), name.as_str());
            let _ = writeln!(out, "### Tool call: {}\n", safe_text(name));
            code_block(out, &shorten(&safe_text(&tool_input(input))));
        }
        (
            _,
            Block::ToolResult {
                call_id,
                content,
                is_error,
                ..
            },
        ) => {
            let name = calls.get(call_id.as_str()).copied().unwrap_or("tool");
            let outcome = if *is_error { "failed" } else { "result" };
            let _ = writeln!(out, "#### {} {outcome}\n", safe_text(name));
            code_block(out, &shorten(&safe_text(content)));
        }
        (_, Block::Opaque { raw, .. }) if raw["type"] == "compaction" => {
            out.push_str("_The provider compacted the earlier context here._\n\n");
        }
        _ => {}
    }
}

fn write_user_text(out: &mut String, tasks: &mut usize, text: &str) {
    match classify(text) {
        Text::Task { text, findings } => {
            write_task(out, tasks, text, findings);
        }
        Text::Verification(output) => {
            out.push_str("### Required verification\n\n");
            code_block(out, &shorten(&safe_text(output)));
        }
        Text::Background(output) => {
            out.push_str("### Background task result\n\n");
            code_block(out, &shorten(&safe_text(output)));
        }
        Text::AgentMessage { heading, body } => {
            let _ = writeln!(out, "### {heading}\n");
            code_block(out, &shorten(&safe_text(&body)));
        }
    }
}

pub(crate) fn transcript(
    config: &SessionConfig,
    messages: &[Message],
    inputs: &[Option<TaskInput>],
    goals: &[(usize, GoalEvaluation)],
    notices: &[(usize, String)],
    status: &str,
    report: Option<&str>,
) -> String {
    let mut out = header(config, status);
    let mut calls = HashMap::new();
    let mut tasks = 0;
    let mut goals = goals.iter().peekable();
    let mut notices = notices.iter().peekable();
    for (index, (message, input)) in with_task_inputs(messages, inputs).enumerate() {
        while let Some((_, notice)) = notices.next_if(|(after, _)| *after <= index) {
            write_peer_idle_notice(&mut out, notice);
        }
        if let Some(input) = input {
            write_task(&mut out, &mut tasks, &input.text, input.findings.as_deref());
        } else if message.has_user_input() && !message.has_user_text() {
            write_task(&mut out, &mut tasks, "[Image attachment]", None);
        }
        for block in &message.blocks {
            write_block(
                &mut out,
                &mut tasks,
                &mut calls,
                message.role,
                block,
                input.is_some(),
            );
        }
        while let Some((_, evaluation)) = goals.next_if(|(after, _)| *after <= index + 1) {
            let title = crate::goal::evaluation_title(evaluation.verdict);
            let _ = writeln!(out, "### {title}\n");
            code_block(
                &mut out,
                &safe_text(&format!("{}\n{}", evaluation.condition, evaluation.reason)),
            );
        }
    }
    for (_, notice) in notices {
        write_peer_idle_notice(&mut out, notice);
    }
    if let Some(report) = report {
        let _ = writeln!(out, "## Final report\n\n{}\n", safe_text(report.trim()));
    }
    out
}

fn write_peer_idle_notice(out: &mut String, notice: &str) {
    out.push_str("### Peer\n\n");
    code_block(out, &safe_text(notice));
}

pub(crate) fn saved_transcript(saved: &SavedSession) -> String {
    transcript(
        &saved.config,
        &saved.messages,
        &saved.task_inputs,
        &saved.context.goal_evaluations,
        &saved.context.peer_idle_notices,
        &status(saved),
        saved
            .completed_report
            .as_deref()
            .or(saved.rejected_report.as_deref()),
    )
}
