use super::Live;
use super::section::{Kind, Section};
use crate::runtime::tool_rows;
use crate::tui::{ResponseLine, render};
use crossterm::style::Color;
use std::io::{self, IsTerminal, Write};

#[derive(Clone, Default)]
pub(super) struct Scrollback {
    pub(super) next: usize,
    pub(super) opening_prompt: Option<usize>,
}

impl Live {
    pub(crate) fn is_fullscreen(&self) -> bool {
        self.0
            .lock()
            .expect("live transcript")
            .presentation
            .fullscreen_edit_reviews
    }

    pub(crate) fn print_unseen(&self, replies: &ResponseLine, closing: bool) -> io::Result<()> {
        let sections = self.take_unseen(closing);
        let mut out = io::stdout().lock();
        if !out.is_terminal() {
            return Ok(());
        }
        let mut after_tool = false;
        for section in sections {
            let tool = section.kind.is_tool();
            if !(tool && after_tool) {
                write!(out, "\r\n")?;
            }
            after_tool = tool;
            if section.kind == Kind::Reply {
                if crate::tui::colors_enabled() {
                    replies.begin_reply();
                } else {
                    write!(out, "● Assistant\r\n")?;
                }
                replies.append(&mut out, section.body.trim())?;
                replies.finish_reply();
                replies.finish();
                continue;
            }
            for row in section.scrollback_rows(render::columns()) {
                write!(out, "{row}\r\n")?;
            }
        }
        out.flush()
    }

    pub(super) fn take_unseen(&self, closing: bool) -> Vec<Section> {
        let mut transcript = self.0.lock().expect("live transcript");
        let start = transcript.scrollback.next.min(transcript.sections.len());
        let end = if closing {
            transcript.sections.len()
        } else {
            (start..transcript.sections.len())
                .find(|index| {
                    transcript.sections[*index].kind == Kind::ToolCall
                        && !transcript.results.contains_key(index)
                })
                .unwrap_or(transcript.sections.len())
        };
        transcript.scrollback.next = end;
        (start..end)
            .filter(|index| {
                Some(*index) != transcript.scrollback.opening_prompt
                    && !transcript.results.contains_key(index)
            })
            .map(|index| &transcript.sections[index])
            .filter(|section| section.kind.is_tool() || section.kind.is_message())
            .cloned()
            .collect()
    }
}

impl Kind {
    fn is_tool(self) -> bool {
        matches!(
            self,
            Self::ToolCall | Self::Tool | Self::BashResult | Self::Error
        )
    }

    fn is_message(self) -> bool {
        matches!(self, Self::Prompt | Self::Reply)
    }
}

impl Section {
    fn scrollback_rows(&self, width: usize) -> Vec<String> {
        let color = crate::tui::colors_enabled();
        let labelled = |heading: &str, tint, text: &str| -> Vec<String> {
            render::labelled(heading, tint, text, width)
                .iter()
                .map(|row| render::styled(row, color))
                .collect()
        };
        let compact = self.compact_tool.as_ref();
        if self.kind == Kind::Prompt || compact.is_none() && !self.title.contains(" · ") {
            return labelled(&self.title, self.kind.color(), &self.body);
        }
        let (mark, tint) = match self.kind {
            Kind::Error => ("✗", Color::Red),
            Kind::ToolCall => ("▸", Color::Yellow),
            _ => ("✓", Color::Green),
        };
        let name = compact.map_or_else(
            || {
                let title = self.title.strip_prefix("Tool · ").unwrap_or(&self.title);
                title.split(" · ").next().unwrap_or(title)
            },
            |tool| tool.label.trim_start_matches([mark, " "].concat().as_str()),
        );
        let target = compact.map_or("", |tool| tool.target.as_str());
        let first_line = || self.body.lines().find(|line| !line.trim().is_empty());
        let outcome = match (compact, self.kind) {
            (_, Kind::ToolCall) => "",
            (Some(tool), _) => tool.outcome.as_str(),
            (None, _) => first_line().unwrap_or_default(),
        };
        if self.kind != Kind::Error {
            return tool_rows(mark, tint, name, target, outcome, width);
        }
        let mut rows = tool_rows(mark, tint, name, target, "", width);
        rows.extend(labelled("  └", tint, outcome));
        rows
    }
}
