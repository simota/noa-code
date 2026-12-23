use std::io::{self, Write};
use std::ops::Range;

use crossterm::style::Color;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::FileDiff;
use super::parse::header_path;
use crate::tui::{clip_with_ellipsis, safe_text, styled_label, theme};

pub(super) struct PatchLine {
    pub(super) text: String,
    style: PatchStyle,
    highlights: Vec<Range<usize>>,
    pub(super) grammar: Option<&'static crate::tui::syntax::Grammar>,
}

impl PartialEq for PatchLine {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text && self.style == other.style && self.highlights == other.highlights
    }
}

impl Eq for PatchLine {}

impl PatchLine {
    pub(super) fn new(text: String, in_hunk: bool) -> Self {
        let style = PatchStyle::classify(&text, in_hunk);
        Self {
            text,
            style,
            highlights: Vec::new(),
            grammar: None,
        }
    }

    pub(super) fn with_grammar(mut self, path: &str, enabled: bool) -> Self {
        if enabled
            && matches!(
                self.style,
                PatchStyle::Context | PatchStyle::Added | PatchStyle::Removed
            )
        {
            self.grammar = crate::tui::syntax::for_path(path);
        }
        self
    }

    fn wrapped(self, width: usize) -> Vec<Self> {
        const CONTINUATION: &str = "↳ ";
        if width <= 2 * CONTINUATION.width() || self.text.width() <= width {
            return vec![self];
        }
        let mut rows = Vec::new();
        let mut start = 0;
        while start < self.text.len() {
            let prefix = if start == 0 { "" } else { CONTINUATION };
            let mut used = prefix.width();
            let end = self.text[start..]
                .char_indices()
                .find(|&(offset, ch)| {
                    used += ch.width().unwrap_or(0);
                    offset > 0 && used > width
                })
                .map_or(self.text.len(), |(offset, _)| start + offset);
            rows.push(Self {
                text: format!("{prefix}{}", &self.text[start..end]),
                style: self.style,
                highlights: self
                    .highlights
                    .iter()
                    .filter(|range| range.start < end && range.end > start)
                    .map(|range| {
                        range.start.max(start) - start + prefix.len()
                            ..range.end.min(end) - start + prefix.len()
                    })
                    .collect(),
                grammar: self.grammar,
            });
            start = end;
        }
        rows
    }

    fn write_code(
        &self,
        out: &mut impl Write,
        text: &str,
        grammar: &crate::tui::syntax::Grammar,
        (base, background): (Option<Color>, Option<Color>),
    ) -> io::Result<()> {
        let marker = text.chars().next().map_or(0, char::len_utf8);
        let code = &text[marker..];
        let colors = std::iter::once(base).chain(
            crate::tui::syntax::colors(code, grammar)
                .into_iter()
                .map(|color| color.map(theme::color).or(base)),
        );
        let mut segments: Vec<(&str, Option<Color>)> = Vec::new();
        let mut start = 0;
        let mut current = base;
        for ((byte, _), color) in text.char_indices().zip(colors) {
            if byte > start && color != current {
                segments.push((&text[start..byte], current));
                start = byte;
            }
            current = color;
        }
        segments.push((&text[start..], current));
        for (segment, color) in segments.into_iter().filter(|(text, _)| !text.is_empty()) {
            match (color, background) {
                (Some(color), _) => styled_label(out, segment, color, background)?,
                (None, Some(background)) => {
                    styled_label(out, segment, theme::color(Color::White), Some(background))?
                }
                (None, None) => write!(out, "{segment}")?,
            }
        }
        Ok(())
    }

    pub(super) fn write(
        &self,
        out: &mut impl Write,
        width: usize,
        context: Option<Color>,
        rejected: bool,
        default_background: Option<Color>,
    ) -> io::Result<()> {
        let clipped =
            (width > 0 && self.text.width() > width).then(|| clip_with_ellipsis(&self.text, width));
        let text = clipped.as_deref().unwrap_or(&self.text);
        if rejected {
            let (foreground, background) = self.style.rejected_colors();
            return match foreground.or(context) {
                Some(color) => styled_label(
                    out,
                    text,
                    theme::color(color),
                    background.or(default_background),
                ),
                None => write!(out, "{text}"),
            };
        }
        let syntax = self
            .grammar
            .filter(|_| self.highlights.is_empty() && crate::tui::colors_enabled());
        if let Some(grammar) = syntax
            && self.style == PatchStyle::Context
        {
            return self.write_code(
                out,
                text,
                grammar,
                (context.map(theme::color), default_background),
            );
        }
        let (foreground, background, word) = match self.style {
            PatchStyle::Context | PatchStyle::Marker => {
                return match context {
                    Some(color) => styled_label(out, text, theme::color(color), default_background),
                    None => write!(out, "{text}"),
                };
            }
            PatchStyle::Header => {
                return styled_label(out, text, theme::color(Color::White), default_background);
            }
            PatchStyle::Hunk => {
                return styled_label(out, text, theme::color(Color::Cyan), default_background);
            }
            PatchStyle::Added => (
                Color::Green,
                theme::Token::DiffAdded,
                Some(theme::Token::DiffAddedWord),
            ),
            PatchStyle::Removed => (
                Color::Red,
                theme::Token::DiffRemoved,
                Some(theme::Token::DiffRemovedWord),
            ),
        };
        let background = theme::custom_color(background);
        let word = word.and_then(theme::custom_color);
        let foreground = theme::color(if background.is_some() {
            Color::White
        } else {
            foreground
        });
        let background = background.or(default_background);
        if let Some(grammar) = syntax {
            return self.write_code(out, text, grammar, (Some(foreground), background));
        }
        let Some(word) =
            word.filter(|_| !self.highlights.is_empty() && crate::tui::colors_enabled())
        else {
            return styled_label(out, text, foreground, background);
        };
        let end = if clipped.is_some() {
            text.len() - '…'.len_utf8()
        } else {
            text.len()
        };
        let mut cursor = 0;
        for range in self.highlights.iter().take_while(|range| range.start < end) {
            if cursor < range.start {
                styled_label(out, &text[cursor..range.start], foreground, background)?;
            }
            cursor = range.end.min(end);
            styled_label(out, &text[range.start..cursor], foreground, Some(word))?;
        }
        if cursor < text.len() {
            styled_label(out, &text[cursor..], foreground, background)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PatchStyle {
    Context,
    Marker,
    Header,
    Hunk,
    Added,
    Removed,
}

impl PatchStyle {
    fn classify(line: &str, in_hunk: bool) -> Self {
        match line.as_bytes().first() {
            Some(b'+') if in_hunk => Self::Added,
            Some(b'-') if in_hunk => Self::Removed,
            Some(b'+' | b'-') => Self::Header,
            Some(b'@') if line.starts_with("@@") => Self::Hunk,
            Some(b'\\') if in_hunk => Self::Marker,
            _ => Self::Context,
        }
    }

    fn is_change(&self) -> bool {
        matches!(self, Self::Added | Self::Removed | Self::Marker)
    }

    fn rejected_colors(&self) -> (Option<Color>, Option<Color>) {
        match self {
            Self::Added => (
                Some(Color::Grey),
                theme::custom_color(theme::Token::DiffAddedDimmed),
            ),
            Self::Removed => (
                Some(Color::Grey),
                theme::custom_color(theme::Token::DiffRemovedDimmed),
            ),
            Self::Header => (Some(Color::White), None),
            Self::Hunk => (Some(Color::Cyan), None),
            Self::Marker | Self::Context => (None, None),
        }
    }
}

pub(in crate::tui) fn rejected_line_colors(
    line: &str,
    in_hunk: bool,
) -> (Option<Color>, Option<Color>) {
    PatchStyle::classify(line, in_hunk).rejected_colors()
}

fn highlight_words(lines: &mut [PatchLine]) {
    for group in lines.chunk_by_mut(|a, b| a.style.is_change() && b.style.is_change()) {
        if group.len() < 2 {
            continue;
        }
        let texts = |style| {
            group
                .iter()
                .filter(|line| line.style == style)
                .map(|line| &line.text[1..])
                .collect::<Vec<_>>()
        };
        let removed = texts(PatchStyle::Removed);
        let added = texts(PatchStyle::Added);
        if removed.is_empty() || added.is_empty() {
            continue;
        }
        let Some(highlights) = noa_code_tools::word_highlights(&removed, &added) else {
            continue;
        };
        let mut removed = highlights.removed.into_iter();
        let mut added = highlights.added.into_iter();
        for line in group {
            let ranges = match line.style {
                PatchStyle::Added => added.next(),
                PatchStyle::Removed => removed.next(),
                _ => continue,
            }
            .expect("one highlight list per changed line");
            line.highlights = ranges
                .into_iter()
                .map(|range| range.start + 1..range.end + 1)
                .collect();
        }
    }
}

impl FileDiff {
    pub(super) fn with_highlights(mut self) -> Self {
        highlight_words(&mut self.lines);
        self
    }
}

pub(in crate::tui) fn write_diff(
    out: &mut impl Write,
    diff: &str,
    colored: bool,
    rejected: bool,
    line_end: &str,
) -> io::Result<()> {
    write_wrapped_diff(out, diff, (colored, rejected), line_end, None)
}

pub(in crate::tui) fn write_wrapped_diff(
    out: &mut impl Write,
    diff: &str,
    (colored, rejected): (bool, bool),
    line_end: &str,
    width: Option<usize>,
) -> io::Result<()> {
    let text = match width {
        Some(_) => safe_text(diff).replace('\t', "    "),
        None => safe_text(diff),
    };
    if !colored && width.is_none() {
        return write!(out, "{}", text.replace('\n', line_end));
    }
    let mut in_hunk = false;
    let mut path = String::new();
    let highlighting = crate::tui::terminal_options::options().diff_highlighting;
    let mut lines: Vec<_> = text
        .lines()
        .map(|line| {
            if let Some(paths) = line.strip_prefix("diff --git ") {
                in_hunk = false;
                path = header_path(paths).to_owned();
            }
            if !in_hunk && let Some(target) = line.strip_prefix("+++ b/") {
                path = target.trim_end_matches('\t').to_owned();
            }
            in_hunk |= line.starts_with("@@");
            PatchLine::new(line.to_owned(), in_hunk).with_grammar(&path, highlighting)
        })
        .collect();
    if !rejected
        && (theme::custom_color(theme::Token::DiffAddedWord).is_some()
            || theme::custom_color(theme::Token::DiffRemovedWord).is_some())
    {
        highlight_words(&mut lines);
    }
    for line in lines {
        for row in line.wrapped(width.unwrap_or(usize::MAX)) {
            if colored {
                row.write(out, 0, None, rejected, None)?;
            } else {
                write!(out, "{}", row.text)?;
            }
            write!(out, "{line_end}")?;
        }
    }
    Ok(())
}
