use super::search;
use super::wrap::{LineState, LinkLayout, wrap_lines, wrap_searchable};
use crate::tui::{file_preview, issue_links, mouse, styled_label, theme};
use crossterm::event::Event;
use crossterm::style::Color;
use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;

pub(in crate::tui) type ScreenRow = (String, Option<Color>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) struct Disclosure {
    pub(in crate::tui) group: usize,
    pub(in crate::tui) columns: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::tui) struct TranscriptRow {
    pub(in crate::tui) text: String,
    pub(in crate::tui) foreground: Option<Color>,
    pub(in crate::tui) background: Option<Color>,
    pub(super) user_prompt: bool,
    pub(in crate::tui) disclosure: Option<Disclosure>,
    pub(in crate::tui) links: Vec<file_preview::Hit>,
}

impl From<ScreenRow> for TranscriptRow {
    fn from((text, foreground): ScreenRow) -> Self {
        Self::new(text, foreground)
    }
}

impl TranscriptRow {
    pub(in crate::tui) fn new(text: String, foreground: Option<Color>) -> Self {
        Self {
            text,
            foreground,
            background: None,
            user_prompt: false,
            disclosure: None,
            links: Vec::new(),
        }
    }

    pub(in crate::tui) fn display_line(
        line: (&str, usize, bool),
        color: Color,
        links: &[issue_links::Reference],
        options: file_preview::Links,
    ) -> Vec<Self> {
        let targets = file_preview::references(line.0, links, options);
        let mut plain = Vec::new();
        let mut hits = Vec::new();
        wrap_lines(
            std::iter::once(line),
            Some(color),
            &mut plain,
            LinkLayout {
                urls: links,
                targets: &targets,
                hits: Some(&mut hits),
                syntax: false,
                markdown: false,
            },
            None,
        );
        let mut rows = Vec::with_capacity(plain.len());
        Self::append_wrapped(&mut rows, plain, hits);
        rows
    }

    pub(super) fn style_prompt(rows: &mut [Self], shell: bool) {
        let background = theme::message_background(shell);
        for row in rows {
            row.background = background;
            row.user_prompt = !shell;
        }
    }

    pub(super) fn wrap(
        text: &str,
        width: usize,
        color: Option<Color>,
        rows: &mut Vec<Self>,
        links: &[issue_links::Reference],
        matches: Option<&mut search::Matches>,
        max_prose_width: Option<usize>,
    ) {
        Self::wrap_with_links(
            text,
            width,
            color,
            rows,
            (links, &[], false),
            matches,
            max_prose_width,
        );
    }

    pub(super) fn wrap_with_links(
        text: &str,
        width: usize,
        color: Option<Color>,
        rows: &mut Vec<Self>,
        (urls, targets, syntax): (&[issue_links::Reference], &[file_preview::Reference], bool),
        matches: Option<&mut search::Matches>,
        max_prose_width: Option<usize>,
    ) {
        Self::layout(
            text,
            width,
            color,
            rows,
            LinkLayout {
                urls,
                targets,
                syntax,
                ..Default::default()
            },
            matches,
            max_prose_width,
        );
    }

    pub(super) fn reply(
        text: &str,
        width: usize,
        rows: &mut Vec<Self>,
        (urls, targets): (&[issue_links::Reference], &[file_preview::Reference]),
        full: bool,
        matches: Option<&mut search::Matches>,
        max_prose_width: Option<usize>,
    ) {
        Self::layout(
            text,
            width,
            None,
            rows,
            LinkLayout {
                urls,
                targets,
                syntax: true,
                markdown: !full,
                hits: None,
            },
            matches,
            max_prose_width,
        );
    }

    pub(super) fn reply_from(
        state: &mut LineState,
        text: (&str, Option<&str>),
        width: usize,
        rows: &mut Vec<Self>,
        targets: &[file_preview::Reference],
        full: bool,
    ) {
        let mut plain = Vec::new();
        let mut hits = Vec::new();
        state.wrap(
            text,
            width,
            None,
            &mut plain,
            LinkLayout {
                urls: &[],
                targets,
                syntax: true,
                markdown: !full,
                hits: Some(&mut hits),
            },
            None,
        );
        Self::append_wrapped(rows, plain, hits);
    }

    fn layout(
        text: &str,
        width: usize,
        color: Option<Color>,
        rows: &mut Vec<Self>,
        layout: LinkLayout<'_>,
        matches: Option<&mut search::Matches>,
        max_prose_width: Option<usize>,
    ) {
        let mut plain = Vec::new();
        let mut hits = Vec::new();
        let start = rows.len();
        wrap_searchable(
            text,
            width,
            color,
            &mut plain,
            LinkLayout {
                hits: Some(&mut hits),
                ..layout
            },
            matches.map(|matches| (matches, start)),
            max_prose_width,
        );
        Self::append_wrapped(rows, plain, hits);
    }

    fn append_wrapped(
        rows: &mut Vec<Self>,
        plain: Vec<ScreenRow>,
        hits: Vec<(usize, file_preview::Hit)>,
    ) {
        let start = rows.len();
        rows.extend(plain.into_iter().map(Self::from));
        for (offset, hit) in hits {
            rows[start + offset].links.push(hit);
        }
    }

    pub(in crate::tui) fn write(&self, out: &mut impl Write, text: &str) -> io::Result<()> {
        if let Some(color) = self
            .foreground
            .or_else(|| self.background.map(|_| Color::White))
        {
            styled_label(out, text, theme::color(color), self.background)
        } else {
            write!(out, "{text}")
        }
    }
}

#[derive(Default)]
pub(in crate::tui) struct MessageHover {
    pub(super) pointer: Option<(u16, u16)>,
    pub(super) width: usize,
    pub(super) messages: Vec<Range<usize>>,
}

impl MessageHover {
    pub(in crate::tui) fn frame(
        &mut self,
        rows: &mut [TranscriptRow],
        top: usize,
        width: usize,
        fullscreen: bool,
    ) -> bool {
        self.messages.clear();
        let Some(color) = theme::custom_color(theme::Token::UserMessageBackgroundHover)
            .filter(|_| fullscreen && crate::tui::colors_enabled())
        else {
            self.pointer = None;
            return false;
        };
        self.width = width;
        let mut row = top;
        for group in rows.chunk_by(|a, b| a.user_prompt == b.user_prompt) {
            let end = row + group.len();
            if group[0].user_prompt {
                self.messages.push(row..end);
            }
            row = end;
        }
        if let Some(hovered) = self.at(self.pointer) {
            for row in &mut rows[hovered.start - top..hovered.end - top] {
                row.background = Some(color);
            }
        }
        !self.messages.is_empty()
    }

    pub(in crate::tui) fn event(
        &mut self,
        capture: Option<&mouse::Capture>,
        event: &Event,
    ) -> bool {
        let next = match event {
            Event::Mouse(event) => {
                let Some(point) = capture.and_then(|capture| capture.hover(*event)) else {
                    return false;
                };
                Some(point)
            }
            Event::FocusLost => None,
            _ => return false,
        };
        let previous = std::mem::replace(&mut self.pointer, next);
        self.at(previous) != self.at(next)
    }

    pub(super) fn at(&self, pointer: Option<(u16, u16)>) -> Option<&Range<usize>> {
        let (column, row) = pointer?;
        let row = usize::from(row);
        (usize::from(column) < self.width)
            .then(|| self.messages.iter().find(|message| message.contains(&row)))
            .flatten()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::tui) struct RowPosition {
    pub(super) section: usize,
    pub(super) row: usize,
}

impl RowPosition {
    pub(in crate::tui) fn line(section: usize) -> Self {
        Self { section, row: 0 }
    }

    pub(in crate::tui) fn section(self) -> usize {
        self.section
    }
}

#[derive(Clone, Default)]
pub(in crate::tui) struct RowList(Vec<RowChunk>);

#[derive(Clone)]
enum RowChunk {
    Shared(Arc<Vec<TranscriptRow>>),
    Owned(Vec<TranscriptRow>),
}

impl RowChunk {
    fn rows(&self) -> &[TranscriptRow] {
        match self {
            Self::Shared(rows) => rows,
            Self::Owned(rows) => rows,
        }
    }
}

impl From<Vec<TranscriptRow>> for RowList {
    fn from(rows: Vec<TranscriptRow>) -> Self {
        Self(vec![RowChunk::Owned(rows)])
    }
}

impl RowList {
    pub(super) fn push(&mut self, row: TranscriptRow) {
        if let Some(RowChunk::Owned(rows)) = self.0.last_mut() {
            rows.push(row);
        } else {
            self.0.push(RowChunk::Owned(vec![row]));
        }
    }

    pub(super) fn share(&mut self, rows: Arc<Vec<TranscriptRow>>) {
        if !rows.is_empty() {
            self.0.push(RowChunk::Shared(rows));
        }
    }

    pub(super) fn len(&self) -> usize {
        self.0.iter().map(|chunk| chunk.rows().len()).sum()
    }

    pub(super) fn get(&self, mut index: usize) -> Option<&TranscriptRow> {
        for chunk in &self.0 {
            let rows = chunk.rows();
            if index < rows.len() {
                return Some(&rows[index]);
            }
            index -= rows.len();
        }
        None
    }

    pub(super) fn last(&self) -> Option<&TranscriptRow> {
        self.0.iter().rev().find_map(|chunk| chunk.rows().last())
    }

    pub(super) fn only_mut(&mut self) -> Option<&mut TranscriptRow> {
        if self.len() != 1 {
            return None;
        }
        let chunk = self.0.iter_mut().find(|chunk| !chunk.rows().is_empty())?;
        if let RowChunk::Shared(rows) = chunk {
            *chunk = RowChunk::Owned(rows.to_vec());
        }
        match chunk {
            RowChunk::Owned(rows) => rows.first_mut(),
            RowChunk::Shared(_) => None,
        }
    }
}
