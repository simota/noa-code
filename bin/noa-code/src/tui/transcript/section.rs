use super::notices::Tone;
use super::rows::{Disclosure, TranscriptRow};
use super::{Presentation, search};
use crate::sessions;
use crate::tui::text::fit_hint;
use crate::tui::{clip_with_ellipsis, file_preview, issue_links, render, report_text, safe_text};
use crate::wall_clock::TimeFormat;
use crossterm::style::Color;
use std::borrow::Cow;
use unicode_width::UnicodeWidthStr;

const REPLY_PREVIEW_LINES: usize = 8;
pub(super) const COLLAPSED_REPLY_LINES: usize = 12;

#[derive(Clone, PartialEq)]
pub(super) struct Section {
    pub(super) title: String,
    pub(super) body: String,
    pub(super) kind: Kind,
    pub(super) issues: Vec<issue_links::Issue>,
    pub(super) timestamp: Option<u64>,
    pub(super) disclosure: Option<usize>,
    pub(super) compact_tool: Option<CompactTool>,
}

#[derive(Clone, PartialEq)]
pub(super) struct CompactTool {
    pub(super) label: String,
    pub(super) target: String,
    pub(super) outcome: String,
}

impl CompactTool {
    const MIN_TARGET_WIDTH: usize = 12;

    pub(super) fn width(&self) -> usize {
        self.row(usize::MAX).width()
    }

    pub(super) fn row(&self, width: usize) -> String {
        let outcome = match (self.outcome.as_str(), self.target.as_str()) {
            ("", _) => String::new(),
            (outcome, "") => outcome.to_owned(),
            (outcome, _) => format!(" · {outcome}"),
        };
        let room = width.saturating_sub(self.label.width() + 2);
        let target_room = room
            .saturating_sub(outcome.width())
            .max(Self::MIN_TARGET_WIDTH);
        let target = clip_with_ellipsis(&self.target, target_room);
        clip_with_ellipsis(&format!("{}  {target}{outcome}", self.label), width)
    }
}

#[test]
fn a_long_target_gives_way_before_the_outcome() {
    let tool = CompactTool {
        label: "✓ bash".to_owned(),
        target: "cargo test --workspace --no-fail-fast".to_owned(),
        outcome: "42 lines".to_owned(),
    };
    assert_eq!(
        tool.row(80),
        "✓ bash  cargo test --workspace --no-fail-fast · 42 lines"
    );
    assert_eq!(tool.row(40), "✓ bash  cargo test --workspa… · 42 lines");
}

#[derive(Default)]
pub(super) struct Detail {
    pub(super) full: bool,
    pub(super) reveal_advice: bool,
    pub(super) preview_peers: bool,
    pub(super) continued: bool,
    pub(super) expanded: Option<bool>,
    pub(super) links: file_preview::Links,
}

impl Section {
    pub(super) fn new(kind: Kind, title: &str, body: &str) -> Self {
        Self {
            title: safe_text(title).replace(['\n', '\t'], " "),
            body: safe_text(body),
            kind,
            issues: Vec::new(),
            timestamp: None,
            disclosure: None,
            compact_tool: None,
        }
    }

    pub(super) fn open_by_default(&self) -> bool {
        self.kind == Kind::Reply
    }

    pub(super) fn display_title(&self, format: &TimeFormat) -> Cow<'_, str> {
        self.timestamp
            .and_then(|seconds| format.transcript_timestamp(seconds))
            .map_or_else(
                || Cow::Borrowed(self.title.as_str()),
                |timestamp| Cow::Owned(format!("{} · {timestamp}", self.title)),
            )
    }

    pub(super) fn append_rows(
        &self,
        rows: &mut Vec<TranscriptRow>,
        width: usize,
        detail: Detail,
        presentation: &Presentation,
        mut matches: Option<&mut search::Matches>,
    ) {
        if self.kind == Kind::PeerMessage
            && detail.preview_peers
            && !detail.full
            && detail.expanded != Some(true)
        {
            let (preview, omitted) =
                crate::peer_messaging::conversation_preview(&self.title, &self.body, width);
            let mut row = TranscriptRow::new(preview, Some(Color::DarkGrey));
            if omitted && detail.expanded == Some(false) {
                row.disclosure = self.disclosure.map(|group| Disclosure {
                    group,
                    columns: row.text.width(),
                });
            }
            rows.push(row);
            rows.push(TranscriptRow::default());
            return;
        }
        if detail.expanded == Some(false)
            && let Some(tool) = &self.compact_tool
        {
            let color = match self.kind {
                Kind::ToolCall => Color::Yellow,
                Kind::Error => Color::Red,
                _ => Color::Grey,
            };
            let mut row = TranscriptRow::new(
                clip_with_ellipsis(&format!("[+] {}", tool.row(width.saturating_sub(4))), width),
                Some(color),
            );
            row.disclosure = self
                .disclosure
                .map(|group| Disclosure { group, columns: 3 });
            rows.push(row);
            return;
        }
        if let Kind::Notice(_) | Kind::Command = self.kind {
            let notice: Vec<_> = self
                .notice_rows(width)
                .into_iter()
                .map(|row| (row, None))
                .collect();
            if let Some(matches) = &mut matches {
                matches.add(rows.len(), &notice);
            }
            rows.extend(notice.into_iter().map(TranscriptRow::from));
            rows.push(TranscriptRow::default());
            return;
        }
        if !self.title.is_empty() && !detail.continued {
            let label = self.display_title(&presentation.time_format);
            let label = if let Some(expanded) = detail.expanded {
                let marker = if expanded { "[−]" } else { "[+]" };
                Cow::Owned(format!("{marker} {label}"))
            } else {
                label
            };
            let title = (fit_hint(&label, width), Some(self.kind.color()));
            if let Some(matches) = &mut matches {
                matches.add(rows.len(), std::slice::from_ref(&title));
            }
            let mut title = TranscriptRow::from(title);
            title.disclosure = self
                .disclosure
                .filter(|_| detail.expanded.is_some())
                .map(|group| Disclosure { group, columns: 3 });
            rows.push(title);
        }
        if self.kind == Kind::RejectedEdit {
            self.append_rejected_diff(rows, width, matches);
            rows.push(TranscriptRow::default());
            return;
        }
        let mut omitted = 0;
        let (text, references) = if self.kind == Kind::Advisor && !detail.reveal_advice
            || self.kind == Kind::AgentMessage && detail.expanded == Some(false)
        {
            (Cow::Borrowed(""), Vec::new())
        } else if self.kind == Kind::Thinking && detail.expanded == Some(false) {
            omitted = self.body.trim_end().lines().count();
            (Cow::Borrowed(""), Vec::new())
        } else if self.kind == Kind::Reply && detail.expanded == Some(false) {
            let (text, mut references) = self.display_body(false, presentation);
            let body = text.trim_end();
            let cut = body
                .match_indices('\n')
                .nth(REPLY_PREVIEW_LINES - 1)
                .map_or(body.len(), |(index, _)| index);
            omitted = body[cut..].lines().filter(|line| !line.is_empty()).count();
            references.retain(|reference| reference.span.end <= cut);
            (Cow::Owned(body[..cut].to_owned()), references)
        } else if detail.expanded == Some(false) && self.kind == Kind::ShellRunning {
            let body = self.body.trim_end_matches('\n');
            let start = body
                .rmatch_indices('\n')
                .nth(2)
                .map_or(0, |(index, _)| index + 1);
            let tail = sessions::shorten(&body[start..]);
            let tail = if start > 0 {
                format!("… earlier shell output\n{tail}")
            } else {
                tail
            };
            (Cow::Owned(tail), Vec::new())
        } else if detail.expanded == Some(false)
            && matches!(self.kind, Kind::ShellPrompt | Kind::Attachment)
        {
            (Cow::Owned(sessions::shorten(&self.body)), Vec::new())
        } else {
            self.display_body(
                detail.full || detail.expanded == Some(true) || self.kind == Kind::Advisor,
                presentation,
            )
        };
        let since = rows.len();
        let links = file_preview::references(
            &text,
            &references,
            file_preview::Links {
                preview: detail.links.preview && matches!(self.kind, Kind::Reply | Kind::ToolCall),
                ..detail.links
            },
        );
        if self.kind == Kind::Attachment
            && self.title.is_empty()
            && links.is_empty()
            && references.is_empty()
        {
            for line in text.lines() {
                let width = width.saturating_sub(1).max(1);
                let copyable = !line.trim().contains(' ');
                let wrapped = if copyable {
                    render::wrap(&render::cells(line, render::Style::PLAIN), width, &[], &[])
                } else {
                    report_text::line_rows(line, width)
                };
                let wrapped: Vec<_> = wrapped
                    .iter()
                    .map(|row| (render::plain(row), None))
                    .collect();
                if let Some(matches) = &mut matches {
                    matches.add(rows.len(), &wrapped);
                }
                rows.extend(wrapped.into_iter().map(TranscriptRow::from));
            }
        } else if self.kind == Kind::Reply {
            TranscriptRow::reply(
                &text,
                width,
                rows,
                (&references, &links),
                detail.full,
                matches,
                Some(
                    presentation
                        .max_prose_width
                        .unwrap_or_else(|| width.saturating_sub(1).max(1)),
                ),
            );
        } else {
            TranscriptRow::wrap_with_links(
                &text,
                width,
                (self.kind == Kind::Thinking).then_some(Color::Grey),
                rows,
                (&references, &links, false),
                matches,
                self.kind
                    .wraps_at_words()
                    .then(|| width.saturating_sub(1).max(1)),
            );
        }
        if self.kind.is_prompt() {
            TranscriptRow::style_prompt(&mut rows[since..], self.kind == Kind::ShellPrompt);
        }
        if omitted > 0 {
            let lines = if omitted == 1 { "line" } else { "lines" };
            rows.push(TranscriptRow::new(
                clip_with_ellipsis(&format!("… +{omitted} {lines}"), width),
                Some(Color::DarkGrey),
            ));
        }
        rows.push(TranscriptRow::default());
    }

    fn append_rejected_diff(
        &self,
        rows: &mut Vec<TranscriptRow>,
        width: usize,
        mut matches: Option<&mut search::Matches>,
    ) {
        let mut in_hunk = false;
        for line in self.body.lines() {
            in_hunk |= line.starts_with("@@");
            let (foreground, background) =
                crate::tui::diff_panel::rejected_line_colors(line, in_hunk);
            let first = rows.len();
            TranscriptRow::wrap(
                line,
                width,
                foreground,
                rows,
                &[],
                matches.as_deref_mut(),
                None,
            );
            for row in &mut rows[first..] {
                row.background = background;
            }
        }
    }

    pub(super) fn display_body(
        &self,
        full: bool,
        links: &Presentation,
    ) -> (Cow<'_, str>, Vec<issue_links::Reference>) {
        if self.kind == Kind::BashResult
            && let Some(template) = links.pr_url_template.as_deref()
            && let Some(link) =
                crate::background_sessions::links::tool_result_request_link(&self.body, template)
        {
            if issue_links::request_links_enabled() {
                let (text, span) = if full {
                    (Cow::Borrowed(self.body.as_str()), link.source_span)
                } else {
                    let span = 0..link.label.len();
                    (Cow::Owned(link.label), span)
                };
                return (
                    text,
                    vec![issue_links::Reference {
                        span,
                        url: link.destination,
                    }],
                );
            }
            if !full {
                return (
                    Cow::Owned(format!("{}  {}", link.label, link.destination)),
                    Vec::new(),
                );
            }
        }
        let text = if full {
            Cow::Borrowed(self.body.as_str())
        } else {
            match self.kind {
                Kind::Advisor => Cow::Borrowed(""),
                Kind::ToolCall | Kind::Tool | Kind::BashResult | Kind::Error => {
                    Cow::Owned(sessions::shorten(&self.body))
                }
                _ => Cow::Borrowed(self.body.as_str()),
            }
        };
        let references = links
            .issue_host
            .as_ref()
            .map_or_else(Vec::new, |host| host.resolve(&self.issues));
        (text, references)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Prompt,
    ShellPrompt,
    ShellRunning,
    Reply,
    Thinking,
    Advisor,
    Attachment,
    AgentMessage,
    PeerMessage,
    ToolCall,
    Tool,
    BashResult,
    Error,
    RejectedEdit,
    Notice(Tone),
    Command,
}

impl Kind {
    pub(super) fn color(self) -> Color {
        match self {
            Self::Prompt | Self::ShellPrompt => Color::Blue,
            Self::Reply | Self::Command => Color::Cyan,
            Self::Thinking
            | Self::Attachment
            | Self::Advisor
            | Self::ShellRunning
            | Self::AgentMessage
            | Self::PeerMessage => Color::Grey,
            Self::ToolCall | Self::Tool | Self::BashResult => Color::Yellow,
            Self::Error | Self::RejectedEdit => Color::Red,
            Self::Notice(tone) => tone.color(),
        }
    }

    fn wraps_at_words(self) -> bool {
        matches!(
            self,
            Self::Prompt | Self::Thinking | Self::Attachment | Self::AgentMessage
        )
    }

    pub(super) fn is_prompt(self) -> bool {
        matches!(self, Self::Prompt | Self::ShellPrompt)
    }
}
