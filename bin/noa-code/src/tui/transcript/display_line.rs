use super::Presentation;
use super::rows::TranscriptRow;
use super::section::{Detail, Kind, Section};
use crate::tui::{clip_with_ellipsis, issue_links};
use crossterm::style::Color;
use std::collections::HashSet;
use unicode_width::UnicodeWidthStr;

pub(in crate::tui) struct DisplayLine {
    pub(in crate::tui) text: String,
    pub(in crate::tui) color: Color,
    pub(in crate::tui) links: Vec<issue_links::Reference>,
    pub(in crate::tui) linkify: bool,
    pub(in crate::tui) preview: bool,
    pub(in crate::tui) prose: bool,
    pub(in crate::tui) prompt: PromptLine,
    pub(super) peer: Option<Box<Section>>,
}

impl DisplayLine {
    pub(in crate::tui) fn peer_message(sender: &str, body: &str, group: usize) -> Self {
        let mut section = Section::new(Kind::PeerMessage, &format!("Message from {sender}"), body);
        section.disclosure = Some(group);
        Self::from_peer_section(section)
    }

    pub(super) fn from_peer_section(section: Section) -> Self {
        Self {
            text: String::new(),
            color: Color::DarkGrey,
            links: Vec::new(),
            linkify: false,
            preview: false,
            prose: false,
            prompt: PromptLine::Other,
            peer: Some(Box::new(section)),
        }
    }

    pub(in crate::tui) fn peer_rows(
        &self,
        width: usize,
        full: bool,
        disclose: bool,
        expanded: &HashSet<usize>,
    ) -> Option<Vec<TranscriptRow>> {
        let section = self.peer.as_deref()?;
        let mut rows = Vec::new();
        section.append_rows(
            &mut rows,
            width,
            Detail {
                full,
                preview_peers: true,
                expanded: section
                    .disclosure
                    .filter(|_| disclose && width >= 5 && !full)
                    .map(|group| expanded.contains(&group)),
                ..Detail::default()
            },
            &Presentation::default(),
            None,
        );
        Some(rows)
    }
}

pub(in crate::tui) enum PromptLine {
    Other,
    Start(Box<str>),
    Continuation,
}

pub(super) fn prompt_preview(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| !line.is_empty())
}

impl PromptLine {
    pub(in crate::tui) fn start(text: &str) -> Self {
        prompt_preview(text).map_or(Self::Continuation, |preview| Self::Start(preview.into()))
    }
}

pub(in crate::tui) fn previous_prompt_title(preview: &str, width: usize) -> Option<String> {
    let prefix = "↑ Previous prompt · ";
    let prefix = if prefix.width() < width {
        prefix
    } else {
        "↑ "
    };
    let room = width.checked_sub(prefix.width()).filter(|room| *room > 0)?;
    let preview = clip_with_ellipsis(&preview.replace('\t', " "), room);
    Some(format!("{prefix}{preview}"))
}

pub(in crate::tui) fn display_lines<'a>(
    text: &'a str,
    color: Color,
    references: Vec<issue_links::Reference>,
    max_prose_width: Option<usize>,
    linkify: bool,
) -> impl Iterator<Item = DisplayLine> + use<'a> {
    let mut references = references.into_iter().peekable();
    let mut offset = 0;
    let mut layout = max_prose_width.map(crate::tui::prose::Layout::new);
    let mut lines = text.split_inclusive('\n').peekable();
    std::iter::from_fn(move || {
        let line = lines.next()?;
        let prose = layout
            .as_mut()
            .is_some_and(|layout| layout.is_prose(line, lines.peek().copied()));
        let end = offset + line.len();
        let mut links = Vec::new();
        while let Some(mut link) = references.next_if(|link| link.span.start < end) {
            link.span = link.span.start - offset..link.span.end - offset;
            links.push(link);
        }
        offset = end;
        Some(DisplayLine {
            text: line.trim_end_matches('\n').to_owned(),
            color,
            links,
            linkify,
            preview: false,
            prose,
            prompt: PromptLine::Other,
            peer: None,
        })
    })
}
