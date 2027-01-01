use super::display_line::{
    DisplayLine, PromptLine, display_lines, previous_prompt_title, prompt_preview,
};
use super::prose_width;
use super::rows::{RowList, RowPosition, TranscriptRow};
use super::section::{Detail, Kind, Section};
use super::{Transcript, search};
use crate::tui::{clip_with_ellipsis, file_preview, safe_text};
use crossterm::style::Color;
use std::collections::{HashSet, VecDeque};
use std::ops::Range;

#[derive(Clone, Copy, Default)]
pub(in crate::tui) enum ScrollAction {
    #[default]
    Stay,
    Move(isize),
    Start,
    End,
}

#[derive(Default)]
pub(in crate::tui) struct FullscreenScroll {
    pub(super) top: Option<RowPosition>,
    pub(super) paused_at: Option<usize>,
    pub(super) auto_scroll: Option<bool>,
    pub(in crate::tui) action: ScrollAction,
    pub(in crate::tui) disclosure_enabled: bool,
    pub(in crate::tui) render_every_message: bool,
    pub(in crate::tui) links: file_preview::Links,
    pub(super) expanded: HashSet<usize>,
    pub(super) expand_all: bool,
    pub(super) reveal: Option<RowPosition>,
}

#[derive(Default)]
pub(in crate::tui) struct FullscreenRows {
    pub(in crate::tui) rows: Vec<TranscriptRow>,
    pub(in crate::tui) positions: Vec<RowPosition>,
    pub(in crate::tui) below: bool,
    pub(in crate::tui) new_messages: usize,
    pub(in crate::tui) previous_prompt: Option<(RowPosition, String)>,
}

impl FullscreenRows {
    pub(in crate::tui) fn jump_label(&self, width: usize, key: Option<&str>) -> Option<String> {
        if !self.below {
            return None;
        }
        let mut label = match self.new_messages {
            0 => "Jump to bottom".to_owned(),
            1 => "Jump to bottom · 1 new message".to_owned(),
            count => format!("Jump to bottom · {count} new messages"),
        };
        if let Some(key) = key {
            label.push_str(" · ");
            label.push_str(key);
        }
        Some(if width >= "Jump to bottom".len() {
            clip_with_ellipsis(&label, width)
        } else {
            clip_with_ellipsis("Latest", width)
        })
    }
}

struct FullscreenWindow<Rows> {
    pub(super) sections: Range<usize>,
    pub(super) rows: Rows,
}

impl<Rows: Fn(usize) -> RowList> FullscreenWindow<Rows> {
    pub(super) fn start(&self) -> RowPosition {
        RowPosition {
            section: self.sections.start,
            row: 0,
        }
    }

    pub(super) fn forward(
        &self,
        top: RowPosition,
    ) -> impl Iterator<Item = (RowPosition, TranscriptRow)> {
        (top.section.max(self.sections.start)..self.sections.end).flat_map(move |section| {
            let skip = if section == top.section { top.row } else { 0 };
            let rows = (self.rows)(section);
            (skip..rows.len())
                .filter_map(move |row| Some((RowPosition { section, row }, rows.get(row)?.clone())))
        })
    }

    fn backward(&self, end: RowPosition) -> impl Iterator<Item = (RowPosition, TranscriptRow)> {
        (self.sections.start..end.section.saturating_add(1).min(self.sections.end))
            .rev()
            .flat_map(move |section| {
                let limit = if section == end.section {
                    end.row
                } else {
                    usize::MAX
                };
                let rows = (self.rows)(section);
                (0..rows.len().min(limit)).rev().filter_map(move |row| {
                    Some((RowPosition { section, row }, rows.get(row)?.clone()))
                })
            })
    }
}

impl FullscreenScroll {
    pub(in crate::tui) fn reveal(&mut self, position: RowPosition) {
        self.reveal = Some(position);
    }

    pub(in crate::tui) fn toggle_disclosure(&mut self, group: usize, heading: RowPosition) {
        if !self.expanded.remove(&group) {
            self.expanded.insert(group);
        }
        self.reveal(heading);
    }

    pub(in crate::tui) fn toggle_all_disclosures(&mut self) {
        self.expand_all = !self.expand_all;
        self.expanded.clear();
    }

    pub(in crate::tui) fn forget_disclosure(&mut self, group: usize) {
        self.expanded.remove(&group);
    }

    pub(in crate::tui) fn insert_sections(&mut self, start: usize, len: usize) {
        if let Some(top) = &mut self.top
            && top.section >= start
        {
            top.section += len;
        }
    }

    pub(in crate::tui) fn render<Rows: Into<RowList>>(
        &mut self,
        height: usize,
        auto_scroll: bool,
        count: usize,
        sections: Range<usize>,
        rows: impl Fn(usize, &HashSet<usize>) -> Rows,
    ) -> FullscreenRows {
        if height == 0 {
            return FullscreenRows::default();
        }
        if self.auto_scroll.replace(auto_scroll) == Some(false) && auto_scroll {
            self.paused_at = None;
        }
        let rendered: Option<Vec<_>> = self.render_every_message.then(|| {
            sections
                .clone()
                .map(|section| rows(section, &self.expanded).into())
                .collect()
        });
        let start = sections.start;
        let window = FullscreenWindow {
            sections,
            rows: |section: usize| match &rendered {
                Some(rendered) => rendered[section - start].clone(),
                None => rows(section, &self.expanded).into(),
            },
        };
        let action = std::mem::take(&mut self.action);
        let reveal = self.reveal.take();
        if reveal.is_some() {
            self.paused_at.get_or_insert(count);
        }
        let top = reveal.or_else(|| match action {
            ScrollAction::Stay if self.paused_at.is_some() => self.top,
            ScrollAction::Stay | ScrollAction::End => None,
            ScrollAction::Start => Some(window.start()),
            ScrollAction::Move(delta) => self.top.and_then(|top| {
                if delta < 0 {
                    Some(
                        window
                            .backward(top)
                            .nth(delta.unsigned_abs() - 1)
                            .map_or_else(|| window.start(), |(position, _)| position),
                    )
                } else {
                    window
                        .forward(top)
                        .nth(delta as usize)
                        .map(|(position, _)| position)
                }
            }),
        });
        let mut rows: Vec<_> = top
            .into_iter()
            .flat_map(|top| window.forward(top).take(height + 1))
            .collect();
        let below = rows.len() > height;
        if below {
            rows.pop();
        } else if rows.len() < height
            && (!matches!(action, ScrollAction::Stay)
                || self.paused_at.is_none()
                || rows.is_empty())
        {
            rows = window
                .backward(RowPosition {
                    section: window.sections.end,
                    row: 0,
                })
                .take(height)
                .collect();
            rows.reverse();
        }
        let move_toward_bottom = matches!(action, ScrollAction::Move(delta) if delta > 0);
        if matches!(action, ScrollAction::End) || move_toward_bottom && !below {
            self.paused_at = (!auto_scroll).then_some(count);
        } else if below || !auto_scroll {
            self.paused_at.get_or_insert(count);
        }
        self.top = rows.first().map(|(position, _)| *position);
        let (positions, rows) = rows.into_iter().unzip();
        FullscreenRows {
            rows,
            positions,
            below,
            new_messages: self
                .paused_at
                .map_or(0, |paused| count.saturating_sub(paused)),
            previous_prompt: None,
        }
    }
}

impl Transcript {
    pub(in crate::tui) fn fullscreen_rows(
        &self,
        (width, height): (usize, usize),
        full: bool,
        auto_scroll: bool,
        scroll: &mut FullscreenScroll,
    ) -> FullscreenRows {
        let sections = self.sections.len();
        let pending = usize::from(self.next_task.is_some());
        let streaming = usize::from(!self.partial.is_empty());
        let active = usize::from(self.advisor_activity.is_some());
        let disclosure = scroll.disclosure_enabled && width >= 5 && !full;
        let compact_tools = disclosure && crate::tui::surface::enabled(width);
        let expand_all = scroll.expand_all;
        let links = scroll.links;
        self.section_rows.next_frame();
        let mut frame = scroll.render(
            height,
            auto_scroll,
            self.visible_messages + pending + streaming + active,
            0..sections + pending + streaming + active,
            |index, expanded| {
                let mut rows = RowList::default();
                if self.sections.get(index).is_some() {
                    if disclosure && self.follows_call(index) {
                        return rows;
                    }
                    let result = self.results.get(&index).filter(|_| disclosure).copied();
                    let is_open = |section: &Section| {
                        section.disclosure.filter(|_| disclosure).map(|group| {
                            let open = expand_all || section.open_by_default();
                            expanded.contains(&group) != open
                        })
                    };
                    let merged = result.filter(|&result| {
                        compact_tools && self.result_fits_call(index, result, width, is_open)
                    });
                    let shown = match (merged, result) {
                        (Some(result), _) => [Some(result), None],
                        (None, result) => [Some(index), result],
                    };
                    for (order, shown) in shown.into_iter().flatten().enumerate() {
                        if order == 1
                            && let Some(row) = rows.only_mut()
                            && row.foreground.is_some()
                        {
                            row.foreground = Some(Color::Grey);
                        }
                        let section = &self.sections[shown];
                        self.section_rows.append(
                            (shown, section),
                            &mut rows,
                            width,
                            Detail {
                                full,
                                links,
                                preview_peers: true,
                                continued: !full
                                    && section.kind == Kind::Reply
                                    && section.disclosure.is_none()
                                    && self.resumes_reply_after_tools(shown, Some(&section.title)),
                                expanded: is_open(section),
                                ..Detail::default()
                            },
                            &self.presentation,
                        );
                    }
                    if rows.last().is_some_and(|row| !row.text.is_empty())
                        && !self.continues_tool_group(index, sections + pending + streaming)
                    {
                        rows.push(TranscriptRow::default());
                    }
                } else if index == sections
                    && let Some((task, _)) = &self.next_task
                {
                    let mut prompt = vec![TranscriptRow::new(
                        clip_with_ellipsis("You", width),
                        Some(Color::Blue),
                    )];
                    TranscriptRow::wrap(
                        &safe_text(task),
                        width,
                        None,
                        &mut prompt,
                        &[],
                        None,
                        Some(prose_width(None, width)),
                    );
                    TranscriptRow::style_prompt(&mut prompt[1..], false);
                    rows = prompt.into();
                } else if index == sections + pending + streaming
                    && let Some(activity) = &self.advisor_activity
                {
                    rows.push(TranscriptRow::new(
                        clip_with_ellipsis(activity, width),
                        Some(Color::Grey),
                    ));
                } else {
                    rows = self.partial_rows(width, links, full);
                }
                rows
            },
        );
        if frame.below
            && let Some(&top) = frame.positions.first()
        {
            frame.previous_prompt = self.previous_prompt(top, width);
        }
        frame
    }

    fn resumes_reply_after_tools(&self, before: usize, title: Option<&str>) -> bool {
        let earlier = &self.sections[..before];
        if earlier
            .last()
            .is_some_and(|section| section.kind == Kind::Reply)
        {
            return false;
        }
        earlier
            .iter()
            .rev()
            .take_while(|section| !section.kind.is_prompt())
            .any(|section| {
                section.kind == Kind::Reply && title.is_none_or(|title| section.title == title)
            })
    }

    fn follows_call(&self, index: usize) -> bool {
        self.paired_results.contains(&index)
    }

    fn result_fits_call(
        &self,
        call: usize,
        result: usize,
        width: usize,
        is_open: impl Fn(&Section) -> Option<bool>,
    ) -> bool {
        let result = &self.sections[result];
        is_open(&self.sections[call]) == Some(false)
            && matches!(result.kind, Kind::Tool | Kind::BashResult)
            && result
                .compact_tool
                .as_ref()
                .is_some_and(|tool| tool.width() + 4 <= width)
    }

    fn continues_tool_group(&self, index: usize, end: usize) -> bool {
        (index + 1..end)
            .find(|&next| !self.follows_call(next))
            .is_none_or(|next| {
                self.sections
                    .get(next)
                    .is_some_and(|section| section.kind == Kind::ToolCall)
            })
    }

    fn partial_rows(&self, width: usize, links: file_preview::Links, full: bool) -> RowList {
        let mut rows = RowList::default();
        let resumes = !full
            && self.next_task.is_none()
            && self.resumes_reply_after_tools(self.sections.len(), None);
        if !resumes {
            rows.push(TranscriptRow::new(
                clip_with_ellipsis("Assistant · streaming", width),
                Some(Color::Cyan),
            ));
        }
        let (settled, pending) = self.streaming_rows.rows(
            &self.partial,
            (width, full),
            file_preview::Links {
                streaming: true,
                ..links
            },
            self.max_prose_width(width),
        );
        rows.share(settled);
        for row in pending {
            rows.push(row);
        }
        rows
    }

    fn max_prose_width(&self, width: usize) -> usize {
        prose_width(self.presentation.max_prose_width, width)
    }

    pub(super) fn append_partial(
        &self,
        rows: &mut Vec<TranscriptRow>,
        width: usize,
        links: file_preview::Links,
        full: bool,
        matches: Option<&mut search::Matches>,
    ) {
        rows.push(TranscriptRow::new(
            clip_with_ellipsis("Assistant · streaming", width),
            Some(Color::Cyan),
        ));
        let max_prose_width = self.max_prose_width(width);
        if matches.is_none() {
            let (settled, pending) = self.streaming_rows.rows(
                &self.partial,
                (width, full),
                file_preview::Links {
                    streaming: true,
                    ..links
                },
                max_prose_width,
            );
            rows.extend_from_slice(&settled);
            rows.extend(pending);
            return;
        }
        let text = safe_text(&self.partial);
        let targets = file_preview::references(
            &text,
            &[],
            file_preview::Links {
                streaming: true,
                ..links
            },
        );
        TranscriptRow::reply(
            &text,
            width,
            rows,
            (&[], &targets),
            full,
            matches,
            Some(max_prose_width),
        );
    }

    pub(super) fn previous_prompt(
        &self,
        top: RowPosition,
        width: usize,
    ) -> Option<(RowPosition, String)> {
        if top.section == self.sections.len() && self.next_task.is_some() {
            return None;
        }
        let index = self.prompt_sections.binary_search(&top.section).err()?;
        let section = *self.prompt_sections.get(index.checked_sub(1)?)?;
        let preview = prompt_preview(&self.sections[section].body)?;
        Some((
            RowPosition::line(section),
            previous_prompt_title(preview, width)?,
        ))
    }

    pub(in crate::tui) fn dimmed_tail(
        &self,
        limit: usize,
        max_prose_width: Option<usize>,
    ) -> VecDeque<DisplayLine> {
        let mut lines = VecDeque::new();
        for section in self.sections.iter().rev() {
            if lines.len() == limit {
                break;
            }
            if section.kind == Kind::PeerMessage {
                lines.push_front(DisplayLine::from_peer_section(section.clone()));
                continue;
            }
            let (preview, references) = section.display_body(false, &self.presentation);
            let is_prompt = section.kind.is_prompt();
            let skip = preview.lines().count().saturating_sub(limit - lines.len());
            let max = if section.kind == Kind::Reply {
                max_prose_width
            } else {
                None
            };
            let linkify = matches!(
                section.kind,
                Kind::Prompt
                    | Kind::ShellPrompt
                    | Kind::Reply
                    | Kind::AgentMessage
                    | Kind::ToolCall
                    | Kind::Tool
                    | Kind::BashResult
            );
            let tail: Vec<_> = display_lines(&preview, Color::DarkGrey, references, max, linkify)
                .skip(skip)
                .map(|mut line| {
                    line.preview = matches!(section.kind, Kind::Reply | Kind::ToolCall);
                    if is_prompt {
                        line.prompt = PromptLine::Continuation;
                    }
                    line
                })
                .collect();
            for line in tail.into_iter().rev().chain(std::iter::once(DisplayLine {
                text: section
                    .display_title(&self.presentation.time_format)
                    .into_owned(),
                color: Color::DarkGrey,
                links: Vec::new(),
                linkify: false,
                preview: false,
                prose: false,
                peer: None,
                prompt: if is_prompt {
                    PromptLine::start(&preview)
                } else {
                    PromptLine::Other
                },
            })) {
                if lines.len() == limit {
                    break;
                }
                lines.push_front(line);
            }
        }
        for (group, line) in lines.iter_mut().enumerate() {
            if let Some(section) = &mut line.peer {
                section.disclosure = Some(group);
            }
        }
        lines
    }
}
