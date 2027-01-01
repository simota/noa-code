use super::rows::ScreenRow;
use super::search;
use crate::tui::{file_preview, issue_links, render};
use crossterm::style::Color;
use std::sync::Arc;
use unicode_width::UnicodeWidthChar;

pub(in crate::tui) fn wrap(
    text: &str,
    width: usize,
    color: Option<Color>,
    rows: &mut Vec<(String, Option<Color>)>,
) {
    wrap_linked(text, width, color, rows, &[], None);
}

pub(in crate::tui) fn wrap_words(
    text: &str,
    width: usize,
    color: Option<Color>,
    rows: &mut Vec<(String, Option<Color>)>,
) {
    let lines = text.split_inclusive('\n').map(|line| (line, width, true));
    wrap_display_lines(lines, color, rows, &[]);
}

pub(in crate::tui) fn wrap_linked(
    text: &str,
    width: usize,
    color: Option<Color>,
    rows: &mut Vec<(String, Option<Color>)>,
    links: &[issue_links::Reference],
    max_prose_width: Option<usize>,
) {
    wrap_searchable(
        text,
        width,
        color,
        rows,
        LinkLayout {
            urls: links,
            ..LinkLayout::default()
        },
        None,
        max_prose_width,
    );
}

#[derive(Default)]
pub(super) struct LinkLayout<'a> {
    pub(super) urls: &'a [issue_links::Reference],
    pub(super) targets: &'a [file_preview::Reference],
    pub(super) hits: Option<&'a mut Vec<(usize, file_preview::Hit)>>,
    pub(super) syntax: bool,
    pub(super) markdown: bool,
}

impl LinkLayout<'_> {
    fn markdown_rows(
        &mut self,
        text: &str,
        offset: usize,
        width: usize,
        (strike, table): (bool, Option<&[usize]>),
        rows: &mut Vec<ScreenRow>,
    ) {
        let end = offset + text.len();
        let mut spans = Vec::new();
        let mut destinations = Vec::new();
        let targets = &self.targets[self.targets.partition_point(|r| r.bytes.end <= offset)..];
        let urls = &self.urls[self.urls.partition_point(|r| r.span.end <= offset)..];
        for target in targets.iter().take_while(|r| r.bytes.start < end) {
            spans.push(target.bytes.start.saturating_sub(offset)..target.bytes.end - offset);
            destinations.push((
                Some(&target.target),
                target
                    .target
                    .web()
                    .filter(|_| issue_links::request_links_enabled()),
            ));
        }
        for url in urls.iter().take_while(|r| r.span.start < end) {
            spans.push(url.span.start.saturating_sub(offset)..url.span.end - offset);
            destinations.push((None, Some(url.url.as_str())));
        }
        for line in render::prose_rows(text, width, strike, &spans, table) {
            let mut links = Vec::new();
            let mut column = 0;
            let mut start = 0;
            for run in line.chunk_by(|a, b| a.1.link == b.1.link) {
                let next = column + render::cells_width(run);
                if let Some(id) = run[0].1.link {
                    let (target, url) = destinations[id.get() as usize - 1];
                    if let Some(url) = url {
                        links.push((start..start + run.len(), url.to_owned()));
                    }
                    if let (Some(target), Some(hits)) = (target, &mut self.hits) {
                        hits.push((
                            rows.len(),
                            file_preview::Hit {
                                cells: column..next,
                                target: target.clone(),
                            },
                        ));
                    }
                }
                column = next;
                start += run.len();
            }
            rows.push((render::linked(&line, true, &links), None));
        }
    }
}

pub(in crate::tui) fn prose_width(max: Option<usize>, width: usize) -> usize {
    max.unwrap_or_else(|| width.saturating_sub(1).max(1))
}

pub(super) fn wrap_searchable(
    text: &str,
    width: usize,
    color: Option<Color>,
    rows: &mut Vec<ScreenRow>,
    links: LinkLayout<'_>,
    matches: Option<(&mut search::Matches, usize)>,
    max_prose_width: Option<usize>,
) {
    let mut state = LineState::new(width, max_prose_width);
    state.wrap((text, None), width, color, rows, links, matches);
}

#[derive(Clone)]
pub(super) struct LineState {
    prose: Option<crate::tui::prose::Layout>,
    fences: crate::tui::syntax::Fences,
    table: render::TableLayout,
}

impl LineState {
    pub(super) fn new(width: usize, max_prose_width: Option<usize>) -> Self {
        Self {
            prose: max_prose_width
                .filter(|&max| max < width)
                .map(crate::tui::prose::Layout::new),
            fences: crate::tui::syntax::Fences::new(),
            table: render::TableLayout::default(),
        }
    }

    pub(super) fn settled_end(&self, text: &str) -> usize {
        self.table.settled_end(text)
    }

    pub(super) fn wrap(
        &mut self,
        (text, following): (&str, Option<&str>),
        width: usize,
        color: Option<Color>,
        rows: &mut Vec<ScreenRow>,
        links: LinkLayout<'_>,
        matches: Option<(&mut search::Matches, usize)>,
    ) {
        if let Some(layout) = &mut self.prose {
            let lines = layout.lines_before(text, following, width);
            wrap_lines_from(
                lines,
                color,
                rows,
                links,
                matches,
                (&mut self.fences, &mut self.table),
            );
        } else {
            let lines = text.split_inclusive('\n').map(|line| (line, width, false));
            wrap_lines_from(
                lines,
                color,
                rows,
                links,
                matches,
                (&mut self.fences, &mut self.table),
            );
        }
    }
}

pub(in crate::tui) fn wrap_display_lines<'a>(
    lines: impl Iterator<Item = (&'a str, usize, bool)>,
    color: Option<Color>,
    rows: &mut Vec<ScreenRow>,
    links: &[issue_links::Reference],
) {
    wrap_lines(
        lines,
        color,
        rows,
        LinkLayout {
            urls: links,
            ..LinkLayout::default()
        },
        None,
    );
}

pub(super) fn wrap_lines<'a>(
    lines: impl Iterator<Item = (&'a str, usize, bool)>,
    color: Option<Color>,
    rows: &mut Vec<ScreenRow>,
    layout: LinkLayout<'_>,
    matches: Option<(&mut search::Matches, usize)>,
) {
    let mut fences = crate::tui::syntax::Fences::new();
    let mut table = render::TableLayout::default();
    let state = (&mut fences, &mut table);
    wrap_lines_from(lines, color, rows, layout, matches, state);
}

fn wrap_lines_from<'a>(
    lines: impl Iterator<Item = (&'a str, usize, bool)>,
    color: Option<Color>,
    rows: &mut Vec<ScreenRow>,
    mut layout: LinkLayout<'_>,
    mut matches: Option<(&mut search::Matches, usize)>,
    (fences, table): (&mut crate::tui::syntax::Fences, &mut render::TableLayout),
) {
    let mut links = layout.urls.iter().peekable();
    let mut targets = layout.targets.iter().peekable();
    let terminal_links = !layout.targets.is_empty() && issue_links::request_links_enabled();
    let options = crate::tui::terminal_options::options();
    let mut fences = (layout.syntax && crate::tui::colors_enabled()).then_some(fences);
    let strike = layout.syntax && options.strikethrough && crate::tui::colors_enabled();
    let mut offset = 0;
    let lines: Vec<_> = lines.collect();
    for (index, &(logical, width, prose)) in lines.iter().enumerate() {
        if layout.markdown {
            let following = lines[index..].iter().map(|(line, ..)| *line);
            table.enter(following, width, strike);
        }
        let first = rows.len();
        let mut row = String::new();
        let mut cells = 0;
        let mut active_link = None;
        let mut underline = false;
        let content = logical.strip_suffix('\n').unwrap_or(logical);
        let content = content.strip_suffix('\r').unwrap_or(content);
        let mut breaks = crate::tui::prose::word_breaks(content, width).peekable();
        let was_code = fences.as_ref().is_some_and(|fences| fences.open());
        let grammar = fences.as_mut().and_then(|fences| fences.code(content));
        let in_code = fences.as_ref().is_some_and(|fences| fences.open());
        let body = content.trim_start();
        let markup = body.starts_with(['#', '-', '*', '+', '>', '|', '_'])
            || body.as_bytes().first().is_some_and(u8::is_ascii_digit)
            || content.contains(['`', '*'])
            || content.contains("](");
        if layout.markdown
            && fences.is_some()
            && width >= 4
            && (was_code != in_code
                || !in_code && markup && content.len() - body.len() + 4 <= width)
        {
            if was_code != in_code {
                let label = if in_code {
                    let content = content.trim_start();
                    let marker = content.find(['`', '~']).unwrap_or(0);
                    let language = content[marker..].trim_start_matches(['`', '~']).trim();
                    format!(
                        "{}╭─ {}",
                        &content[..marker],
                        if language.is_empty() {
                            "code"
                        } else {
                            language
                        }
                    )
                } else {
                    "╰─".to_owned()
                };
                rows.push((
                    crate::tui::clip_with_ellipsis(&label, width),
                    Some(Color::DarkGrey),
                ));
            } else {
                layout.markdown_rows(content, offset, width, (strike, table.widths()), rows);
            }
            if let Some((matches, base)) = &mut matches {
                matches.add(*base + first, &rows[first..]);
            }
            offset += logical.len();
            continue;
        }
        let color = if fences.is_some() && !in_code && crate::tui::prose::is_heading(content) {
            Some(Color::Cyan)
        } else {
            color
        };
        let code = grammar
            .filter(|_| options.code_highlighting)
            .map(|grammar| crate::tui::syntax::colors(content, grammar));
        let marks = (strike && !in_code)
            .then(|| crate::tui::syntax::strikethrough(content))
            .flatten();
        let mut painted = None;
        let mut struck = false;
        for (position, (index, ch)) in content.char_indices().enumerate() {
            let mark = marks.as_ref().map(|marks| marks[position]);
            if mark == Some(crate::tui::syntax::Strike::Marker) {
                continue;
            }
            let size = if ch == '\t' {
                8 - cells % 8
            } else {
                ch.width().unwrap_or(0)
            };
            let break_word = prose && breaks.next_if_eq(&index).is_some();
            if cells > 0 && (cells + size > width || break_word) {
                if active_link.take().is_some() {
                    row.push_str(issue_links::END_LINK);
                }
                if std::mem::take(&mut underline) {
                    row.push_str("\x1b[24m");
                }
                if painted.take().is_some() {
                    row.push_str("\x1b[39m");
                }
                if std::mem::take(&mut struck) {
                    row.push_str("\x1b[29m");
                }
                rows.push((std::mem::take(&mut row), color));
                cells = 0;
            }
            if prose && cells == 0 && rows.len() > first && ch.is_whitespace() {
                continue;
            }
            let index = offset + index;
            while targets.peek().is_some_and(|entry| entry.bytes.end <= index) {
                targets.next();
            }
            let target = targets.peek().filter(|entry| entry.bytes.contains(&index));
            while links.peek().is_some_and(|link| link.span.end <= index) {
                links.next();
            }
            let link = links.peek().filter(|link| link.span.contains(&index));
            let url = match target {
                Some(target) if terminal_links => target.target.web(),
                Some(_) => None,
                None => link.map(|link| link.url.as_str()),
            };
            if url != active_link {
                if active_link.is_some() {
                    row.push_str(issue_links::END_LINK);
                }
                if let Some(url) = url {
                    issue_links::open_link(&mut row, url);
                }
                active_link = url;
            }
            let underline_target = url.is_none() && target.is_some();
            if underline_target != underline {
                underline = underline_target;
                row.push_str(if underline { "\x1b[4m" } else { "\x1b[24m" });
            }
            let strike_here = mark == Some(crate::tui::syntax::Strike::Struck);
            if strike_here != struck {
                struck = strike_here;
                row.push_str(if struck { "\x1b[9m" } else { "\x1b[29m" });
            }
            if let Some(code) = &code
                && code[position] != painted
            {
                painted = code[position];
                row.push_str(&crate::tui::syntax::foreground(painted));
            }
            let start = cells;
            if ch == '\t' {
                let spaces = (8 - cells % 8).min(width - cells);
                row.extend(std::iter::repeat_n(' ', spaces));
                cells += spaces;
            } else {
                row.push(if size > width { '·' } else { ch });
                cells += size.min(width);
            }
            if let Some(target) = target
                && let Some(hits) = &mut layout.hits
                && start < cells
            {
                let ordinal = rows.len();
                if let Some((previous, hit)) = hits.last_mut()
                    && *previous == ordinal
                    && hit.cells.end == start
                    && Arc::ptr_eq(&hit.target, &target.target)
                {
                    hit.cells.end = cells;
                } else {
                    hits.push((
                        ordinal,
                        file_preview::Hit {
                            cells: start..cells,
                            target: target.target.clone(),
                        },
                    ));
                }
            }
        }
        if active_link.is_some() {
            row.push_str(issue_links::END_LINK);
        }
        if underline {
            row.push_str("\x1b[24m");
        }
        if painted.is_some() {
            row.push_str("\x1b[39m");
        }
        if struck {
            row.push_str("\x1b[29m");
        }
        rows.push((row, color));
        if let Some((matches, offset)) = &mut matches {
            matches.add(*offset + first, &rows[first..]);
        }
        offset += logical.len();
    }
}
