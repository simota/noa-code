use std::collections::HashMap;
use std::fmt::Write as _;

use noa_code_core::{Block, Message, Role, StopReason};

pub const HANDOFF_START: &str = "<handoff>\n";
pub const HANDOFF_END: &str = "\n</handoff>\n\n";

const TASKS: usize = 20;
const TASK_CHARS: usize = 4_000;
const ACTIONS: usize = 60;
const ACTION_CHARS: usize = 200;
const REPORT_CHARS: usize = 6_000;
const CARRIED_CHARS: usize = 12_000;

pub fn handoff_brief(tasks: &[String], messages: &[Message], stop: Option<&StopReason>) -> String {
    handoff_brief_from(tasks, messages, stop, carried_summary(messages))
}

pub fn handoff_brief_from(
    tasks: &[String],
    messages: &[Message],
    stop: Option<&StopReason>,
    carried: Option<&str>,
) -> String {
    let reason = match stop {
        Some(StopReason::ContextExceeded) => "it no longer fit in the model's context window",
        _ => "the user asked to continue in a fresh context",
    };
    let mut brief = format!(
        "{HANDOFF_START}This conversation continues earlier work in a fresh context because {reason}. \
        The earlier history is not available here; this summary was built from it without a model. \
        The workspace holds the current state: inspect it (for example git status and git diff) and \
        re-read files before relying on them.\n"
    );
    if let Some(carried) = carried {
        let _ = write!(
            brief,
            "\nSummary carried over from an earlier handoff:\n{}\n",
            clip(carried, CARRIED_CHARS)
        );
    }
    if !tasks.is_empty() {
        brief.push_str("\nEarlier requests, oldest first:\n");
        let skipped = tasks.len().saturating_sub(TASKS);
        if skipped > 0 {
            let _ = writeln!(brief, "({skipped} earlier requests omitted)");
        }
        for (number, task) in tasks.iter().enumerate().skip(skipped) {
            let _ = writeln!(brief, "{}. {}", number + 1, clip(task.trim(), TASK_CHARS));
        }
    }
    let actions = actions(messages);
    if !actions.is_empty() {
        brief.push_str("\nTool calls made, oldest first:\n");
        let skipped = actions.len().saturating_sub(ACTIONS);
        if skipped > 0 {
            let _ = writeln!(brief, "({skipped} earlier calls omitted)");
        }
        for action in &actions[skipped..] {
            let _ = writeln!(brief, "- {action}");
        }
    }
    if let Some(report) = last_report(messages) {
        let _ = write!(
            brief,
            "\nLast text from the assistant:\n{}\n",
            clip_tail(report.trim(), REPORT_CHARS)
        );
    }
    brief.push_str("</handoff>\n\n");
    brief
}

fn carried_summary(messages: &[Message]) -> Option<&str> {
    let first = messages.iter().find(|message| message.role == Role::User)?;
    first.blocks.iter().find_map(|block| match block {
        Block::Text(text) => {
            let start = text.find(HANDOFF_START)? + HANDOFF_START.len();
            let end = text[start..].find(HANDOFF_END)? + start;
            Some(&text[start..end])
        }
        _ => None,
    })
}

fn actions(messages: &[Message]) -> Vec<String> {
    let failed: HashMap<&str, bool> = messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ToolResult {
                call_id, is_error, ..
            } => Some((call_id.as_str(), *is_error)),
            _ => None,
        })
        .collect();
    messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ToolCall { id, name, input } => {
                let outcome = match failed.get(id.as_str()) {
                    Some(true) => " (failed)",
                    Some(false) => "",
                    None => " (no result recorded)",
                };
                Some(format!(
                    "{name} {}{outcome}",
                    clip(&input.to_string(), ACTION_CHARS)
                ))
            }
            _ => None,
        })
        .collect()
}

fn last_report(messages: &[Message]) -> Option<String> {
    messages
        .iter()
        .rev()
        .filter(|message| message.role == Role::Assistant)
        .map(|message| crate::response_text(&message.blocks))
        .find(|text| !text.trim().is_empty())
}

fn clip(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars).collect();
    format!("{kept} [… {} more characters]", total - max_chars)
}

fn clip_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().skip(total - max_chars).collect();
    format!("[… {} earlier characters] {kept}", total - max_chars)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn message(role: Role, blocks: Vec<Block>) -> Message {
        Message { role, blocks }
    }

    #[test]
    fn the_brief_names_requests_calls_and_the_last_report_within_bounds() {
        let huge = "z".repeat(1_000_000);
        let mut messages = vec![message(Role::User, vec![Block::Text(huge.clone())])];
        for index in 0..70 {
            let id = format!("c{index}");
            messages.push(message(
                Role::Assistant,
                vec![
                    Block::Text(format!("step {index}")),
                    Block::ToolCall {
                        id: id.clone(),
                        name: "bash".into(),
                        input: json!({"command": format!("run {index} {huge}")}),
                    },
                ],
            ));
            messages.push(message(
                Role::User,
                vec![Block::ToolResult {
                    call_id: id,
                    content: huge.clone(),
                    parts: Vec::new(),
                    is_error: index == 69,
                }],
            ));
        }
        messages.push(message(
            Role::Assistant,
            vec![Block::ToolCall {
                id: "open".into(),
                name: "read".into(),
                input: json!({"path": "src/lib.rs"}),
            }],
        ));
        let tasks = vec![huge.clone(), "fix the parser".to_owned()];

        let brief = handoff_brief(&tasks, &messages, Some(&StopReason::ContextExceeded));

        assert!(brief.starts_with(HANDOFF_START));
        assert!(brief.ends_with(HANDOFF_END));
        assert!(brief.chars().count() < 40_000, "{}", brief.chars().count());
        assert!(brief.contains("context window"));
        assert!(brief.contains("1. zzz"));
        assert!(brief.contains("[… 996000 more characters]"));
        assert!(brief.contains("2. fix the parser"));
        assert!(brief.contains("(11 earlier calls omitted)"));
        assert!(!brief.contains("run 10 "));
        assert!(brief.contains("- bash {\"command\":\"run 11 zzz"));
        assert!(brief.contains("run 69 zzz"));
        assert!(brief.contains("more characters] (failed)"));
        assert!(brief.contains("- read {\"path\":\"src/lib.rs\"} (no result recorded)"));
        assert!(brief.contains("Last text from the assistant:\nstep 69\n"));
    }

    #[test]
    fn a_second_handoff_carries_the_first_summary() {
        let first = handoff_brief(&["build the cache".into()], &[], None);
        assert!(first.contains("asked to continue in a fresh context"));
        let messages = vec![message(
            Role::User,
            vec![Block::Text(format!(
                "<environment>\nworking directory: /w\n</environment>\n\n{first}add tests"
            ))],
        )];
        let second = handoff_brief(&["add tests".into()], &messages, None);
        assert!(second.contains("Summary carried over from an earlier handoff:\n"));
        assert!(second.contains("1. build the cache"));
        assert!(second.contains("1. add tests"));
        assert_eq!(second.matches(HANDOFF_START).count(), 1);
    }
}
