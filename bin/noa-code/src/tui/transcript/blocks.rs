use super::Transcript;
use super::section::{CompactTool, Kind};
use crate::{peer_messaging, sessions};
use noa_code_agent::ReplyMetadata;
use noa_code_core::Role;
use noa_code_tools::AskUserQuestion;

impl Transcript {
    pub(super) fn push_user_text(&mut self, text: &str) {
        match sessions::classify(text) {
            sessions::Text::Task { text, findings } => {
                self.push(Kind::Prompt, "You", text);
                if let Some(findings) = findings {
                    self.push(Kind::Attachment, "Review findings", findings);
                }
            }
            sessions::Text::Background(text) => {
                self.push(Kind::Attachment, "Background task result", text)
            }
            sessions::Text::AgentMessage { heading, body } => {
                self.push_agent_message(&heading, &body)
            }
            sessions::Text::Verification(text) => {
                self.push(Kind::Attachment, "Verification feedback", text)
            }
        }
    }

    pub(super) fn push_model_context(&mut self, context: &str) {
        if let Some(notice) = crate::ide::context_notice(context) {
            self.push(Kind::Attachment, "IDE", &notice);
        } else if let Some(notice) = crate::mcp::channels::notice(context) {
            self.push(Kind::Attachment, "MCP channel", &notice);
        } else if let Some(notice) = peer_messaging::delivery_failure_notice(context) {
            self.push(Kind::Attachment, "Peer", &notice);
        } else if let Some((sender, body)) = crate::peer_messaging::message(context) {
            self.push_collapsible_message(
                Kind::PeerMessage,
                &format!("Message from {sender}"),
                &body,
            );
        }
    }

    pub(super) fn push_tool_call(
        &mut self,
        role: Role,
        (id, name, input): (&str, &str, &serde_json::Value),
        reply: &str,
    ) {
        let index = self.sections.len();
        self.calls.insert(id.to_owned(), (name.to_owned(), index));
        let arguments = serde_json::to_string_pretty(input).expect("tool input JSON");
        let title = if role == Role::Assistant {
            format!("Tool · {name} · {reply}")
        } else {
            format!("Tool · {name}")
        };
        self.push(Kind::ToolCall, &title, &arguments);
        if matches!(
            name,
            "read" | "write" | "edit" | "bash" | "grep" | "glob" | AskUserQuestion::NAME
        ) && let Some(target) = crate::tui::render::tool_target(input)
        {
            let target = crate::tui::safe_text(&target).replace(['\n', '\t'], " ");
            self.sections[index].compact_tool = Some(CompactTool {
                label: name.to_owned(),
                target,
                outcome: String::new(),
            });
            self.sections[index].disclosure = Some(index);
        }
        self.register_disclosure(index, index);
    }

    pub(super) fn push_tool_result(
        &mut self,
        index: usize,
        call_id: &str,
        content: &str,
        parts: &[noa_code_core::ToolResultPart],
        is_error: bool,
    ) {
        if is_error && let Some(edit) = self.rejected_edits.get(self.message_index, index) {
            self.push(
                Kind::RejectedEdit,
                &format!("Edit rejected for {}", edit.path),
                &edit.diff,
            );
        }
        let result = self.sections.len();
        let (name, call) = self
            .calls
            .get(call_id)
            .map_or(("Tool", result), |(name, index)| (name.as_str(), *index));
        if name == crate::brief::NAME && !is_error {
            let index = self.sections.len();
            self.push(Kind::Reply, "Assistant message", content);
            self.final_reply = Some(index..self.sections.len());
            return;
        }
        if call != result {
            self.results.insert(call, result);
            self.paired_results.insert(result);
        }
        let answers = (name == AskUserQuestion::NAME && !is_error)
            .then(|| content.strip_prefix("User answers\n"))
            .flatten();
        let content = answers.unwrap_or(content);
        let title = if answers.is_some() {
            "Your answers".to_owned()
        } else if is_error {
            format!("{name} · failed")
        } else {
            format!("{name} · result")
        };
        let kind = match (is_error, name) {
            (true, _) => Kind::Error,
            (false, "bash" | "Bash") => Kind::BashResult,
            _ => Kind::Tool,
        };
        self.push(kind, &title, content);
        if answers.is_some() {
            return;
        }
        if let Some(CompactTool {
            label: tool,
            target,
            ..
        }) = &self.sections[call].compact_tool
        {
            let summary = if is_error {
                let reason = self.sections[result]
                    .body
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("failed");
                let reason = crate::tui::render::failure_detail(tool, target, reason);
                CompactTool {
                    label: format!("✗ {tool}"),
                    target: target.clone(),
                    outcome: reason.replace('\t', " "),
                }
            } else if matches!(tool.as_str(), "edit" | "write") && content.lines().count() == 1 {
                let outcome = self.sections[result].body.trim().replace('\t', " ");
                let names_target = outcome.contains(target.as_str());
                CompactTool {
                    label: format!("✓ {tool}"),
                    target: if names_target {
                        String::new()
                    } else {
                        target.clone()
                    },
                    outcome,
                }
            } else if matches!(tool.as_str(), "grep" | "glob") && content.trim() == "no matches" {
                CompactTool {
                    label: format!("✓ {tool}"),
                    target: target.clone(),
                    outcome: "no matches".to_owned(),
                }
            } else {
                let count = crate::tui::render::output_lines(tool, content).count();
                let unit = if count == 1 { "line" } else { "lines" };
                CompactTool {
                    label: format!("✓ {tool}"),
                    target: target.clone(),
                    outcome: format!("{count} {unit}"),
                }
            };
            self.sections[result].compact_tool = Some(summary);
        }
        self.register_disclosure(call, result);
        for warning in parts
            .iter()
            .filter_map(noa_code_core::ToolResultPart::warning)
        {
            self.push(Kind::Tool, "MCP output", warning);
        }
    }

    pub(super) fn push_thinking(&mut self, raw: &serde_json::Value, reply: &str) {
        let summary = if raw["type"] == "thinking" {
            raw["thinking"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
        } else {
            None
        };
        self.push_collapsible_message(
            Kind::Thinking,
            &format!("Thinking · {reply}"),
            summary.unwrap_or("The provider did not return a visible summary."),
        );
    }

    pub(super) fn push_reasoning_summary(&mut self, raw: &serde_json::Value, reply: &str) {
        if let Some(parts) = raw["summary"].as_array() {
            for part in parts {
                if part["type"] == "summary_text"
                    && let Some(summary) =
                        part["text"].as_str().filter(|text| !text.trim().is_empty())
                {
                    self.push_collapsible_message(
                        Kind::Thinking,
                        &format!("Thinking · {reply}"),
                        summary,
                    );
                }
            }
        }
    }

    pub(super) fn finish_reply(&mut self, before: usize, metadata: Option<&ReplyMetadata>) {
        if let Some(timestamp) = metadata.and_then(|metadata| metadata.unix_seconds) {
            for section in &mut self.sections[before..] {
                if matches!(section.kind, Kind::Reply | Kind::ToolCall | Kind::Thinking) {
                    section.timestamp = Some(timestamp);
                }
            }
        }
        let sections = &self.sections[before..];
        self.final_reply = (sections.iter().any(|section| section.kind == Kind::Reply)
            && !sections
                .iter()
                .any(|section| section.kind == Kind::ToolCall))
        .then_some(before..self.sections.len());
    }
}

#[test]
fn compact_transcript_keeps_reasons_and_wraps_reply_words() {
    let mut transcript = Transcript::default();
    for (tool, input, output, error) in [
        (
            "read",
            serde_json::json!({"path":"main.rs"}),
            "/root/path/main.rs: missing file",
            true,
        ),
        (
            "grep",
            serde_json::json!({"pattern":"TODO"}),
            "no matches",
            false,
        ),
    ] {
        transcript.push_tool_call(Role::Assistant, (tool, tool, &input), "Assistant");
        transcript.push_tool_result(0, tool, output, &[], error);
    }
    transcript.push(
        Kind::Reply,
        "Assistant",
        "The project contains several crates.",
    );
    let mut scroll = super::fullscreen::FullscreenScroll {
        disclosure_enabled: true,
        ..Default::default()
    };
    let frame = transcript.fullscreen_rows((35, 20), false, true, &mut scroll);
    assert!(
        frame.rows[1]
            .text
            .starts_with("[+] ✗ read  main.rs · missing file")
    );
    assert!(
        frame.rows[3]
            .text
            .starts_with("[+] ✓ grep  TODO · no matches")
    );
    assert!(frame.rows.iter().any(|row| row.text == "crates."));
}

#[test]
fn fullscreen_keeps_a_completed_tool_on_its_original_line() {
    let mut transcript = Transcript::default();
    let input = serde_json::json!({"path": "src/設定.rs", "limit": 2});
    transcript.push_tool_call(Role::Assistant, ("abc", "read", &input), "Assistant");
    let mut scroll = super::fullscreen::FullscreenScroll {
        disclosure_enabled: true,
        ..Default::default()
    };
    let pending = transcript.fullscreen_rows((80, 20), false, true, &mut scroll);
    transcript.push_tool_result(0, "abc", "one\ntwo", &[], false);
    let done = transcript.fullscreen_rows((80, 20), false, true, &mut scroll);
    assert_eq!(done.positions, pending.positions);
    assert_eq!(done.rows[0].foreground, Some(crossterm::style::Color::Grey));
    assert_eq!(done.rows[0].text, "[+] ✓ read  src/設定.rs · 2 lines");
    scroll.toggle_disclosure(done.rows[0].disclosure.unwrap().group, done.positions[0]);
    let expanded = transcript.fullscreen_rows((80, 20), false, true, &mut scroll);
    assert!(expanded.rows.iter().any(|row| row.text.contains("limit")));
    assert!(expanded.rows.iter().any(|row| row.text == "two"));
}

#[test]
fn fullscreen_tool_pair_expands_without_losing_arguments_or_output() {
    use super::fullscreen::FullscreenScroll;
    let mut transcript = Transcript::default();
    let input = serde_json::json!({"path": "src/main.rs", "limit": 2});
    transcript.push_tool_call(Role::Assistant, ("abc", "read", &input), "Assistant");
    transcript.push_tool_result(0, "abc", "one\ntwo", &[], false);
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..Default::default()
    };
    let collapsed = transcript.fullscreen_rows((40, 20), false, true, &mut scroll);
    assert_eq!(collapsed.rows.len(), 2);
    assert_eq!(collapsed.rows[0].text, "[+] read  src/main.rs");
    assert_eq!(collapsed.rows[1].text, "[+] ✓ read  src/main.rs · 2 lines");
    let group = collapsed.rows[1].disclosure.unwrap().group;
    scroll.toggle_disclosure(group, collapsed.positions[1]);
    let result = transcript.fullscreen_rows((40, 20), false, true, &mut scroll);
    assert!(result.rows.iter().any(|row| row.text == "two"));
    scroll.action = super::fullscreen::ScrollAction::Start;
    let expanded = transcript.fullscreen_rows((40, 20), false, true, &mut scroll);
    assert!(expanded.rows.iter().any(|row| row.text.contains("limit")));
    assert!(expanded.rows.iter().any(|row| row.text == "two"));
}
