use super::Transcript;
use super::prose_width;
use super::rows::TranscriptRow;
use super::section::Kind;
use crate::tui::{clip_with_ellipsis, file_preview, render, safe_text};
use crossterm::style::Color;
use noa_code_core::FileLineChanges;

#[derive(Clone, Default, Eq, PartialEq)]
pub(crate) struct FocusContent {
    pub(super) max_prose_width: Option<usize>,
    pub(super) prompt: String,
    shell_prompt: bool,
    pub(super) answer: String,
    pub(super) tools: usize,
    pub(super) edits: FileLineChanges,
    outcome: Option<Outcome>,
}

#[derive(Clone, Eq, PartialEq)]
struct Outcome {
    heading: String,
    text: String,
    color: Color,
}

impl FocusContent {
    pub(in crate::tui) fn rows(&self, width: usize) -> Vec<TranscriptRow> {
        self.rows_with_prose_width(width, self.max_prose_width, file_preview::Links::default())
    }

    pub(in crate::tui) fn rows_with_prose_width(
        &self,
        width: usize,
        max_prose_width: Option<usize>,
        links: file_preview::Links,
    ) -> Vec<TranscriptRow> {
        let mut rows = vec![TranscriptRow::new(
            clip_with_ellipsis("Focus · /focus toggles · PgUp/PgDn scroll", width),
            Some(Color::Cyan),
        )];
        if !self.prompt.is_empty() {
            rows.push(TranscriptRow::new(String::from("You"), Some(Color::Blue)));
            let first = rows.len();
            TranscriptRow::wrap(
                &self.prompt,
                width,
                None,
                &mut rows,
                &[],
                None,
                (!self.shell_prompt).then(|| prose_width(None, width)),
            );
            TranscriptRow::style_prompt(&mut rows[first..], self.shell_prompt);
        }
        if self.tools != 0 {
            let noun = if self.tools == 1 {
                "tool call"
            } else {
                "tool calls"
            };
            let mut summary = format!("{} {noun}", self.tools);
            if self.edits != FileLineChanges::default() {
                use std::fmt::Write as _;
                let _ = write!(summary, " · +{} −{}", self.edits.added, self.edits.removed);
            }
            rows.push(TranscriptRow::new(
                clip_with_ellipsis(&summary, width),
                Some(Color::Grey),
            ));
        }
        if !self.answer.is_empty() {
            rows.push(TranscriptRow::new(
                String::from("Assistant"),
                Some(Color::Cyan),
            ));
            let targets = file_preview::references(&self.answer, &[], links);
            TranscriptRow::reply(
                &self.answer,
                width,
                &mut rows,
                (&[], &targets),
                false,
                None,
                Some(prose_width(max_prose_width, width)),
            );
        }
        if let Some(outcome) = &self.outcome {
            rows.extend(
                render::labelled(&outcome.heading, outcome.color, &outcome.text, width)
                    .iter()
                    .map(|row| {
                        TranscriptRow::new(render::styled(row, crate::tui::colors_enabled()), None)
                    }),
            );
        }
        rows
    }
}

impl Transcript {
    pub(crate) fn focus_content(&self) -> FocusContent {
        if let Some((task, _)) = &self.next_task {
            return FocusContent {
                prompt: safe_text(task),
                ..FocusContent::default()
            };
        }
        let Some(latest) = self
            .sections
            .iter()
            .rposition(|section| section.kind.is_prompt())
        else {
            return FocusContent::default();
        };
        let answer = self.final_reply.as_ref().map_or_else(String::new, |range| {
            self.sections[range.clone()]
                .iter()
                .filter(|section| section.kind == Kind::Reply)
                .map(|section| section.body.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
        FocusContent {
            max_prose_width: self.presentation.max_prose_width,
            prompt: self.sections[latest].body.clone(),
            shell_prompt: self.sections[latest].kind == Kind::ShellPrompt,
            answer,
            tools: self.sections[latest..]
                .iter()
                .filter(|section| section.kind == Kind::ToolCall)
                .count(),
            edits: self.line_changes,
            outcome: self.latest_outcome().map(|section| Outcome {
                heading: section.title.clone(),
                text: section.body.clone(),
                color: section.kind.color(),
            }),
        }
    }
}
