use std::fmt::Write as _;
use std::io;

use noa_code_agent::{SessionConfig, SessionContext};
use noa_code_core::{Message, StopReason, TokenUsage, ToolSpec};
use serde_json::{Value, json};

use super::{Snapshot, TerminalReport, Window, total_input};
use crate::print_output::Output;
use crate::sessions::ConversationState;
use crate::tui::safe_text;

pub(crate) struct View<'a> {
    pub(crate) model: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) system: &'a str,
    pub(crate) messages: &'a [Message],
    pub(crate) stop: Option<&'a StopReason>,
    pub(crate) context: &'a SessionContext,
}

impl<'a> View<'a> {
    pub(crate) fn current(
        config: &'a SessionConfig,
        state: &'a ConversationState,
        system: &'a str,
    ) -> Self {
        Self {
            model: &config.model,
            provider: &config.provider,
            system,
            messages: &state.history.0,
            stop: state.history.1.as_ref(),
            context: state.journal.context(),
        }
    }

    pub(crate) fn show_before_routing(
        system: &str,
        all: bool,
        capacity: Option<u32>,
    ) -> io::Result<()> {
        let view = View {
            model: "Auto (Jev)",
            provider: "",
            system,
            messages: &[],
            stop: None,
            context: &SessionContext::default(),
        };
        if let Some(capacity) = capacity {
            view.show_terminal(
                all,
                &(view.model.into(), capacity, None),
                std::iter::empty(),
                true,
            )
        } else {
            view.show(all, None)
        }
    }

    pub(super) fn render(&self, all: bool, snapshot: Option<&Snapshot>) -> (String, Value) {
        let (compacted, summary_bytes) =
            self.context.compaction.as_ref().map_or((0, 0), |summary| {
                (summary.message_count(), summary.summary_bytes())
            });
        let active = self.messages.len() - compacted;
        let default_usage = TokenUsage::default();
        let usage = self.context.usage.as_ref().unwrap_or(&default_usage);
        let input = total_input(usage, self.provider == "anthropic");
        let model = safe_text(self.model);
        let mut text =
            format!("Model: {model}\nActive messages: {active}\nCompacted messages: {compacted}");
        if self.context.usage.is_none() {
            text.push_str("\nNo token usage reported for this context yet.");
        } else {
            let count = |value: Option<u64>| value.map_or("unknown".into(), |v| v.to_string());
            write!(
                text,
                "\nLast reported input tokens: {}\nLast reported output tokens: {}",
                count(input),
                count(usage.output_tokens)
            )
            .expect("write to String");
            if all {
                write!(
                    text,
                    "\nCache read input tokens: {}\nCache write input tokens: {}",
                    count(usage.cache_read_input_tokens),
                    count(usage.cache_write_input_tokens)
                )
                .expect("write to String");
            }
        }
        let exceeded = self.stop == Some(&StopReason::ContextExceeded);
        if exceeded {
            text.push_str("\nContext window exceeded. Use /compact or /handoff.");
        }
        let mut data = json!({
            "model": model,
            "active_messages": active,
            "compacted_messages": compacted,
            "input_tokens": input,
            "output_tokens": usage.output_tokens,
            "cache_read_input_tokens": usage.cache_read_input_tokens,
            "cache_write_input_tokens": usage.cache_write_input_tokens,
            "context_exceeded": exceeded,
        });
        if all {
            let files = self
                .system
                .lines()
                .filter_map(|line| {
                    line.strip_prefix("<user_instructions file=\"")
                        .or_else(|| line.strip_prefix("<project_instructions file=\""))
                        .or_else(|| line.strip_prefix("<imported_instructions file=\""))
                        .and_then(|path| path.strip_suffix("\">"))
                })
                .map(safe_text)
                .collect::<Vec<_>>();
            write!(
                text,
                "\nSystem prompt: {} bytes\nCompaction summary: {summary_bytes} bytes",
                self.system.len()
            )
            .expect("write to String");
            if !files.is_empty() {
                text.push_str("\nInstruction files:");
                for file in &files {
                    write!(text, "\n- {file}").expect("write to String");
                    if let Some(tokens) = snapshot.and_then(|snapshot| {
                        snapshot
                            .memory_files
                            .iter()
                            .find(|item| item["path"] == file.as_str())?["tokens"]
                            .as_u64()
                    }) {
                        write!(text, " · {tokens} estimated tokens").expect("write to String");
                    }
                }
            }
            data["system_bytes"] = json!(self.system.len());
            data["summary_bytes"] = json!(summary_bytes);
            data["instruction_files"] = json!(files);
        }
        (text, data)
    }

    pub(crate) fn show(&self, all: bool, output: Option<&mut Output>) -> io::Result<()> {
        let (report, data) = self.render(all, None);
        let report = format!("Context usage\n{report}");
        if let Some(output) = output {
            output.context_usage(&report, data)?;
        } else {
            crate::write_print_report(None, &StopReason::EndTurn, &report)?;
        }
        Ok(())
    }

    pub(crate) fn show_inline(&self, all: bool) -> io::Result<()> {
        crate::tui::print_report(Some("Context usage"), &self.render(all, None).0)
    }

    pub(crate) fn show_terminal(
        &self,
        all: bool,
        (_, max, threshold): &Window,
        tools: impl Iterator<Item = ToolSpec>,
        provisional: bool,
    ) -> io::Result<()> {
        let snapshot = Snapshot::from_history(self.system, tools, self.messages, self.context);
        let anthropic = self.provider == "anthropic";
        let capacity = snapshot.capacity(*max, *threshold, anthropic, None);
        let estimated = self
            .context
            .usage
            .as_ref()
            .and_then(|usage| total_input(usage, anthropic))
            .is_none();
        let mut report = TerminalReport::new(&capacity, all, provisional, estimated);
        if all {
            report.append_tools(
                &snapshot.mcp_tools,
                &snapshot.messages.report()["toolCallsByType"],
            );
        }
        report.body.push('\n');
        report.body.push_str(&self.render(all, Some(&snapshot)).0);
        crate::tui::transcript::Transcript::open_context(report)
    }
}
