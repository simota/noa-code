use std::fmt::Write as _;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use crossterm::style::{Attribute, Color, SetAttribute, SetForegroundColor};
use unicode_width::UnicodeWidthChar;

pub(crate) const CODE: Color = Color::Magenta;
const TAB_STOP: usize = 8;

pub(crate) fn failure_detail<'a>(name: &str, target: &str, outcome: &'a str) -> &'a str {
    if matches!(name, "read" | "write" | "edit")
        && !target.is_empty()
        && let Some((path, reason)) = outcome.split_once(": ")
        && (path == target || (Path::new(path).is_absolute() && Path::new(path).ends_with(target)))
        && !reason.trim().is_empty()
    {
        return reason;
    }
    outcome
}

#[test]
fn file_failures_omit_only_the_repeated_target() {
    let error = "/work/src/main.rs: No such file or directory";
    assert_eq!(
        failure_detail("read", "src/main.rs", error),
        "No such file or directory"
    );
    assert_eq!(failure_detail("read", "other/main.rs", error), error);
    assert_eq!(failure_detail("bash", "src/main.rs", error), error);
}

pub(crate) fn output_lines<'a>(tool: &str, content: &'a str) -> impl Iterator<Item = &'a str> {
    content.lines().skip(usize::from(
        tool == "bash" && content.starts_with("exit: 0\n"),
    ))
}

pub(crate) fn tool_target(input: &serde_json::Value) -> Option<String> {
    if let Some(questions) = input["questions"].as_array() {
        let headers: Vec<_> = questions
            .iter()
            .filter_map(|question| question["header"].as_str())
            .collect();
        if !headers.is_empty() {
            return Some(headers.join(" · "));
        }
    }
    if let (Some(pattern), Some(path), None) = (
        input["pattern"].as_str(),
        input["path"].as_str(),
        input["command"].as_str(),
    ) {
        return Some(format!("{pattern} in {path}"));
    }
    [
        "command",
        "path",
        "file_path",
        "pattern",
        "url",
        "query",
        "question",
        "description",
    ]
    .iter()
    .find_map(|key| input[key].as_str())
    .map(str::to_owned)
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Style {
    pub color: Option<Color>,
    pub bold: bool,
    pub dim: bool,
    pub strike: bool,
    pub(crate) link: Option<std::num::NonZeroU32>,
}

impl Style {
    pub(crate) const PLAIN: Self = Self {
        color: None,
        bold: false,
        dim: false,
        strike: false,
        link: None,
    };

    pub(crate) fn color(color: Color) -> Self {
        Self {
            color: Some(color),
            ..Self::PLAIN
        }
    }

    fn bold(self) -> Self {
        Self { bold: true, ..self }
    }

    fn struck(self) -> Self {
        Self {
            strike: true,
            ..self
        }
    }
}

pub(crate) type Cell = (char, Style);

pub(crate) fn cells(text: &str, style: Style) -> Vec<Cell> {
    styled_cells(text, |_| style)
}

fn styled_cells(text: &str, mut at: impl FnMut(usize) -> Style) -> Vec<Cell> {
    let mut cells = Vec::with_capacity(text.len());
    for (byte, ch) in text.char_indices() {
        let style = at(byte);
        if ch == '\t' {
            let spaces = TAB_STOP - cells.len() % TAB_STOP;
            cells.extend(std::iter::repeat_n((' ', style), spaces));
        } else if !ch.is_control() {
            cells.push((ch, style));
        }
    }
    cells
}

pub(crate) fn cells_width(cells: &[Cell]) -> usize {
    cells.iter().map(|(ch, _)| ch.width().unwrap_or(0)).sum()
}

fn trim_end(row: &mut Vec<Cell>) {
    while row.last().is_some_and(|(ch, _)| *ch == ' ') {
        row.pop();
    }
}

fn trim_start(row: &mut Vec<Cell>) {
    let spaces = row.iter().take_while(|(ch, _)| *ch == ' ').count();
    row.drain(..spaces);
}

fn break_between(before: char, after: char) -> bool {
    before == ' '
        || ((before.width() == Some(2) || after.width() == Some(2))
            && !"（「『【〈《［｛".contains(before)
            && !"、。，．！？：；）」』】〉》］｝".contains(after)
            && after.width() != Some(0))
}

fn last_break(line: &[Cell]) -> Option<usize> {
    (1..line.len())
        .rev()
        .find(|&index| break_between(line[index - 1].0, line[index].0))
}

fn last_path_break(line: &[Cell]) -> Option<usize> {
    let end = line.iter().rposition(|(ch, _)| *ch == '/')? + 1;
    (end < line.len() && end * 2 >= line.len()).then_some(end)
}

#[test]
fn paths_wider_than_the_row_break_after_a_folder() {
    let rows = |text: &str, width| {
        wrap(&cells(text, Style::PLAIN), width, &[], &[])
            .iter()
            .map(|row| plain(row))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows("Saved to /work/reports/january/notes.md", 24),
        ["Saved to", "/work/reports/january/", "notes.md"]
    );
    assert_eq!(rows("/a/bcdefghijklmno", 10), ["/a/bcdefgh", "ijklmno"]);
}

pub(crate) fn wrap(text: &[Cell], width: usize, first: &[Cell], rest: &[Cell]) -> Vec<Vec<Cell>> {
    let width = width.max(1);
    let rest = if cells_width(rest) * 2 > width {
        &[][..]
    } else {
        rest
    };
    let mut rows = Vec::new();
    let mut prefix = first.to_vec();
    let mut line: Vec<Cell> = Vec::new();
    let mut used = 0;
    for &(ch, style) in text {
        let size = ch.width().unwrap_or(0);
        let room = width.saturating_sub(cells_width(&prefix)).max(1);
        if used + size > room && used > 0 {
            if ch == ' ' {
                trim_end(&mut line);
                rows.push([std::mem::replace(&mut prefix, rest.to_vec()), line].concat());
                line = Vec::new();
                used = 0;
                continue;
            }
            let ends_at_boundary = line
                .last()
                .is_some_and(|(last, _)| break_between(*last, ch));
            let mut tail = match last_break(&line).or_else(|| last_path_break(&line)) {
                Some(index) if !ends_at_boundary => line.split_off(index),
                _ => Vec::new(),
            };
            trim_end(&mut line);
            trim_start(&mut tail);
            rows.push([std::mem::replace(&mut prefix, rest.to_vec()), line].concat());
            let room = width.saturating_sub(cells_width(&prefix)).max(1);
            while !tail.is_empty() && cells_width(&tail) + size > room {
                let mut taken = 0;
                let split = tail
                    .iter()
                    .position(|(ch, _)| {
                        taken += ch.width().unwrap_or(0);
                        taken > room
                    })
                    .unwrap_or(tail.len())
                    .max(1);
                let remainder = tail.split_off(split.min(tail.len()));
                rows.push([prefix.clone(), std::mem::replace(&mut tail, remainder)].concat());
            }
            line = tail;
            used = cells_width(&line);
        }
        if line.is_empty() && used == 0 && ch == ' ' && !rows.is_empty() {
            continue;
        }
        let room = width.saturating_sub(cells_width(&prefix)).max(1);
        line.push((if size > room { '·' } else { ch }, style));
        used += size.min(room);
    }
    trim_end(&mut line);
    rows.push([prefix, line].concat());
    rows
}

pub(crate) fn plain(row: &[Cell]) -> String {
    row.iter().map(|(ch, _)| *ch).collect()
}

pub(crate) fn styled(row: &[Cell], color: bool) -> String {
    linked(row, color, &[])
}

pub(crate) fn linked(row: &[Cell], color: bool, links: &[(Range<usize>, String)]) -> String {
    let mut out = String::new();
    let mut current = Style::PLAIN;
    for (index, &(ch, style)) in row.iter().enumerate() {
        if let Some((_, url)) = links.iter().find(|(span, _)| span.start == index) {
            let _ = write!(out, "\x1b]8;;{url}\x1b\\");
        }
        if color && style != current {
            apply(&mut out, style);
            current = style;
        }
        out.push(ch);
        if links.iter().any(|(span, _)| span.end == index + 1) {
            out.push_str("\x1b]8;;\x1b\\");
        }
    }
    if current != Style::PLAIN {
        apply(&mut out, Style::PLAIN);
    }
    out
}

fn apply(out: &mut String, style: Style) {
    let _ = write!(out, "{}", SetAttribute(Attribute::Reset));
    if style.bold {
        let _ = write!(out, "{}", SetAttribute(Attribute::Bold));
    }
    if style.dim {
        let _ = write!(out, "{}", SetAttribute(Attribute::Dim));
    }
    if style.strike {
        let _ = write!(out, "{}", SetAttribute(Attribute::CrossedOut));
    }
    if style.link.is_some() {
        let _ = write!(out, "{}", SetAttribute(Attribute::Underlined));
    }
    if let Some(color) = style.color {
        let _ = write!(out, "{}", SetForegroundColor(color));
    }
}

pub(crate) fn color_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none()
}

pub(crate) fn columns() -> usize {
    crossterm::terminal::size()
        .ok()
        .map(|(columns, _)| usize::from(columns))
        .filter(|columns| *columns > 0)
        .unwrap_or(80)
}

pub(crate) fn labelled(heading: &str, color: Color, text: &str, width: usize) -> Vec<Vec<Cell>> {
    let mut rows = Vec::new();
    let label = cells(heading, Style::color(color));
    let indent = vec![(' ', Style::PLAIN); width_of(heading) + 2];
    for (index, line) in text.split('\n').enumerate() {
        let first = if index == 0 {
            [label.clone(), cells("  ", Style::PLAIN)].concat()
        } else {
            indent.clone()
        };
        rows.extend(wrap(&cells(line, Style::PLAIN), width, &first, &indent));
    }
    rows
}

fn width_of(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

pub(crate) fn paragraph(text: &str, width: usize) -> Vec<String> {
    let color = color_enabled();
    text.split('\n')
        .flat_map(|line| {
            let indent = hanging_indent(line);
            let pad = vec![(' ', Style::PLAIN); indent];
            wrap(&cells(line, Style::PLAIN), width, &[], &pad)
        })
        .map(|row| styled(&row, color))
        .collect()
}

fn hanging_indent(line: &str) -> usize {
    let lead = line.chars().take_while(|ch| *ch == ' ').count();
    let body = &line[lead..];
    if let Some(gap) = body.find("  ")
        && body[..gap].chars().all(|ch| !ch.is_whitespace())
        && !body[..gap].is_empty()
    {
        let spaces = body[gap..].chars().take_while(|ch| *ch == ' ').count();
        return lead + width_of(&body[..gap]) + spaces;
    }
    lead + list_marker(body).map_or(0, str::len)
}

fn list_marker(body: &str) -> Option<&str> {
    if ["- ", "* ", "+ "]
        .iter()
        .any(|marker| body.starts_with(marker))
    {
        return Some(&body[..2]);
    }
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    (digits > 0 && digits < 4)
        .then(|| &body[digits..])
        .filter(|rest| rest.starts_with(". ") || rest.starts_with(") "))
        .map(|_| &body[..digits + 2])
}

#[derive(Default, Clone, PartialEq)]
pub(crate) struct Markdown {
    fence: Option<String>,
    strike: bool,
    reply: Option<ReplyPosition>,
    table: TableLayout,
    pub(crate) max_prose_width: Option<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum ReplyPosition {
    Start,
    Body,
}

impl Markdown {
    pub(crate) fn with_strike(strike: bool) -> Self {
        Self {
            strike,
            ..Self::default()
        }
    }

    pub(crate) fn in_code(&self) -> bool {
        self.fence.is_some()
    }

    pub(crate) fn measure_table(&mut self, lines: &[&str], width: usize) {
        let available = width - self.code_indent(width).len();
        if self.in_code() {
            self.table = TableLayout::default();
        } else {
            self.table
                .enter(lines.iter().copied(), available, self.strike);
        }
    }

    pub(super) fn settled_end(&self, text: &str) -> usize {
        self.table.settled_end(text)
    }

    pub(crate) fn line(&mut self, raw: &str, width: usize, color: bool) -> Vec<String> {
        self.rows(raw, width, color)
            .iter()
            .map(|row| styled(row, color))
            .collect()
    }

    pub(crate) fn rows(&mut self, raw: &str, width: usize, color: bool) -> Vec<Vec<Cell>> {
        let indent = self.code_indent(width);
        let available = width - indent.len();
        let limit = self.max_prose_width.unwrap_or(available).min(available);
        let mut rows = if self.max_prose_width.is_some()
            && !self.in_code()
            && raw.trim_start().starts_with('|')
        {
            wrap(&cells(raw.trim_end(), Style::PLAIN), available, &[], &[])
        } else {
            self.body_rows(raw, limit, color)
        };
        if indent.is_empty() {
            return rows;
        }
        for row in &mut rows {
            if row.is_empty() {
                continue;
            }
            let prefix = if matches!(self.reply, Some(ReplyPosition::Start)) {
                self.reply = Some(ReplyPosition::Body);
                cells("● ", Style::color(Color::Cyan).bold())
            } else {
                cells(indent, Style::PLAIN)
            };
            row.splice(..0, prefix);
        }
        rows
    }

    pub(crate) fn begin_reply(&mut self) {
        self.reply = Some(if self.in_code() {
            ReplyPosition::Body
        } else {
            ReplyPosition::Start
        });
    }

    pub(crate) fn code_indent(&self, width: usize) -> &'static str {
        if self.reply.is_some() && width >= 8 {
            "  "
        } else {
            ""
        }
    }

    fn body_rows(&mut self, raw: &str, width: usize, color: bool) -> Vec<Vec<Cell>> {
        let lead = raw.chars().take_while(|ch| *ch == ' ').count();
        let body = raw[lead..].trim_end();
        if let Some(fence) = &self.fence {
            if body.starts_with(fence.as_str())
                && body.trim_start_matches(fence.as_str()).trim().is_empty()
            {
                self.fence = None;
                return vec![cells(
                    raw.trim_end(),
                    Style {
                        dim: true,
                        ..Style::PLAIN
                    },
                )];
            }
            return vec![cells(raw.trim_end(), Style::color(CODE))];
        }
        if body.starts_with("```") || body.starts_with("~~~") {
            let marker = &body[..3];
            let run = body
                .chars()
                .take_while(|ch| *ch == marker.chars().next().unwrap_or('`'))
                .count();
            self.fence = Some(body[..run].to_owned());
            return vec![cells(
                raw.trim_end(),
                Style {
                    dim: true,
                    ..Style::PLAIN
                },
            )];
        }
        if !color {
            let quote = usize::from(body.starts_with("> ")) * 2;
            let indent = lead + list_marker(body).map_or(quote, str::len);
            let pad = vec![(' ', Style::PLAIN); indent];
            return wrap(&cells(raw.trim_end(), Style::PLAIN), width, &[], &pad);
        }
        prose_rows(raw, width, self.strike, &[], self.table.widths())
    }
}

pub(super) fn prose_rows(
    raw: &str,
    width: usize,
    strike: bool,
    links: &[Range<usize>],
    table: Option<&[usize]>,
) -> Vec<Vec<Cell>> {
    let lead = raw.chars().take_while(|ch| *ch == ' ').count();
    let body = raw[lead..].trim_end();
    if body.starts_with('|') {
        return table_row(body, width, (lead, strike), links, table).unwrap_or_else(|| {
            wrap(
                &inline(raw.trim_end(), Style::PLAIN, strike, 0, links),
                width,
                &[],
                &[],
            )
        });
    }
    let inline =
        |text: &str, style| inline(text, style, strike, lead + body.len() - text.len(), links);
    if body.len() >= 3
        && ["-", "*", "_"]
            .iter()
            .any(|mark| body.chars().all(|ch| ch.to_string() == *mark || ch == ' '))
    {
        let rule = "─".repeat(width.saturating_sub(lead).min(40));
        return vec![cells(
            &rule,
            Style {
                dim: true,
                ..Style::PLAIN
            },
        )];
    }
    let hashes = body.chars().take_while(|ch| *ch == '#').count();
    if (1..=6).contains(&hashes) && body[hashes..].starts_with(' ') {
        let style = Style::color(Color::Cyan).bold();
        let text = inline(body[hashes..].trim(), style);
        return wrap(&text, width, &[], &[]);
    }
    let pad = vec![(' ', Style::PLAIN); lead];
    if let Some(quote) = body.strip_prefix('>') {
        let bar = [pad.clone(), cells("│ ", Style::color(Color::DarkGrey))].concat();
        let text = inline(quote.trim_start(), Style::color(Color::Grey));
        return wrap(&text, width, &bar, &bar);
    }
    if let Some(marker) = list_marker(body) {
        let bullet = if marker.ends_with(". ") || marker.ends_with(") ") {
            marker.to_owned()
        } else {
            "• ".to_owned()
        };
        let first = [pad.clone(), cells(&bullet, Style::color(Color::Cyan))].concat();
        let rest = vec![(' ', Style::PLAIN); lead + width_of(&bullet)];
        return wrap(
            &inline(&body[marker.len()..], Style::PLAIN),
            width,
            &first,
            &rest,
        );
    }
    wrap(&inline(body, Style::PLAIN), width, &pad, &pad)
}

fn is_table_line(line: &str) -> bool {
    line.trim_start().starts_with('|')
}

const MEASURED_TABLE_LINES: usize = 40;

#[derive(Clone, Default, PartialEq)]
pub(super) struct TableLayout {
    open: bool,
    widths: Option<Arc<[usize]>>,
}

impl TableLayout {
    pub(super) fn enter<'a>(
        &mut self,
        lines: impl Iterator<Item = &'a str>,
        width: usize,
        strike: bool,
    ) {
        let mut lines = lines.peekable();
        if !lines.peek().is_some_and(|line| is_table_line(line)) {
            *self = Self::default();
        } else if !self.open {
            let measured: Vec<_> = lines.take(MEASURED_TABLE_LINES).collect();
            self.open = true;
            self.widths = table_widths(&measured, width, strike).map(Arc::from);
        }
    }

    pub(super) fn widths(&self) -> Option<&[usize]> {
        self.widths.as_deref()
    }

    pub(super) fn settled_end(&self, text: &str) -> usize {
        let mut start = text.len();
        let mut lines = 0;
        for line in text.split_inclusive('\n').rev() {
            if !is_table_line(line) {
                return start;
            }
            lines += 1;
            if lines == MEASURED_TABLE_LINES {
                return text.len();
            }
            start -= line.len();
        }
        if self.open { text.len() } else { start }
    }
}

fn table_cells(body: &str) -> Option<&str> {
    let inner = body.strip_prefix('|')?.strip_suffix('|')?;
    let plain = !inner.contains("\\|")
        && inner
            .split('|')
            .all(|cell| cell.matches('`').count().is_multiple_of(2));
    plain.then_some(inner)
}

fn is_table_rule(cell: &str) -> bool {
    let text = cell.trim().trim_matches(':');
    !text.is_empty() && text.bytes().all(|b| b == b'-')
}

fn table_widths(lines: &[&str], width: usize, strike: bool) -> Option<Vec<usize>> {
    let mut widths: Vec<usize> = Vec::new();
    let mut body = Vec::new();
    let mut in_body = false;
    for line in lines.iter().take_while(|line| is_table_line(line)) {
        let cells: Vec<_> = table_cells(line.trim())?.split('|').collect();
        if widths.is_empty() {
            widths.resize(cells.len(), 1);
        }
        if cells.len() != widths.len() {
            return None;
        }
        if cells.iter().all(|cell| is_table_rule(cell)) {
            in_body = true;
            continue;
        }
        let cells: Vec<_> = cells
            .iter()
            .map(|cell| inline(cell.trim(), Style::PLAIN, strike, 0, &[]))
            .collect();
        for (widest, text) in widths.iter_mut().zip(&cells) {
            *widest = (*widest).max(cells_width(text));
        }
        if in_body {
            body.push(cells);
        }
    }
    let count = widths.len();
    if count < 2 || width < 7 * count + 1 {
        return None;
    }
    let mut narrowest: Vec<_> = (0..count).collect();
    narrowest.sort_by_key(|&column| widths[column]);
    let mut remaining = width - 3 * count - 1;
    for (position, column) in narrowest.into_iter().enumerate() {
        widths[column] = widths[column].min(remaining / (count - position));
        remaining -= widths[column];
    }
    let height = |widths: &[usize]| -> usize {
        let row = |cells: &Vec<Vec<Cell>>| {
            let heights = cells.iter().zip(widths);
            heights
                .map(|(text, &width)| wrap(text, width, &[], &[]).len())
                .max()
        };
        body.iter().filter_map(row).sum()
    };
    let even = vec![(width - 1) / count - 3; count];
    (height(&widths) < height(&even)).then_some(widths)
}

fn table_row(
    body: &str,
    width: usize,
    (lead, strike): (usize, bool),
    links: &[Range<usize>],
    widths: Option<&[usize]>,
) -> Option<Vec<Vec<Cell>>> {
    let inner = table_cells(body)?;
    let parts: Vec<_> = inner.split('|').map(str::trim).collect();
    let n = parts.len();
    if n < 2 || width < 7 * n + 1 {
        return None;
    }
    let widths = widths
        .filter(|widths| widths.len() == n)
        .map_or_else(|| vec![(width - 1) / n - 3; n], <[usize]>::to_vec);
    let rule = Style {
        dim: true,
        ..Style::PLAIN
    };
    if parts.iter().all(|cell| is_table_rule(cell)) {
        let segments: Vec<_> = widths.iter().map(|width| "─".repeat(width + 2)).collect();
        return Some(vec![cells(&format!("├{}┤", segments.join("┼")), rule)]);
    }
    let mut offset = lead + 1;
    let columns: Vec<_> = inner
        .split('|')
        .zip(&widths)
        .map(|(cell, &column)| {
            let start = offset + cell.len() - cell.trim_start().len();
            offset += cell.len() + 1;
            wrap(
                &inline(cell.trim(), Style::PLAIN, strike, start, links),
                column,
                &[],
                &[],
            )
        })
        .collect();
    let height = columns.iter().map(Vec::len).max()?;
    Some(
        (0..height)
            .map(|i| {
                let mut row = cells("│", rule);
                for (lines, column) in columns.iter().zip(&widths) {
                    let line = lines.get(i).map_or(&[][..], Vec::as_slice);
                    row.push((' ', Style::PLAIN));
                    row.extend_from_slice(line);
                    row.extend(cells(
                        &" ".repeat(column.saturating_sub(cells_width(line)) + 1),
                        Style::PLAIN,
                    ));
                    row.extend(cells("│", rule));
                }
                row
            })
            .collect(),
    )
}

fn inline(
    text: &str,
    base: Style,
    strike: bool,
    start: usize,
    links: &[Range<usize>],
) -> Vec<Cell> {
    let marks = strike
        .then(|| super::syntax::strikethrough(text))
        .flatten()
        .map(|marks| {
            let mut at = vec![super::syntax::Strike::Plain; text.len() + 1];
            for ((index, _), mark) in text.char_indices().zip(marks) {
                at[index] = mark;
            }
            at
        });
    let mark = |offset: usize| {
        marks
            .as_ref()
            .map_or(super::syntax::Strike::Plain, |marks| marks[offset])
    };
    let mut out = Vec::new();
    let mut append = |part: &str, at: usize, style: Style| {
        out.extend(styled_cells(part, |byte| {
            let pos = start + at + byte;
            let link = links
                .iter()
                .position(|range| range.contains(&pos))
                .and_then(|index| std::num::NonZeroU32::new((index + 1) as u32));
            Style { link, ..style }
        }));
    };
    let mut rest = text;
    let mut bold = false;
    while !rest.is_empty() {
        let offset = text.len() - rest.len();
        let style = if bold { base.bold() } else { base };
        let style = match mark(offset) {
            super::syntax::Strike::Marker => {
                rest = &rest[1..];
                continue;
            }
            super::syntax::Strike::Struck => style.struck(),
            super::syntax::Strike::Plain => style,
        };
        if let Some(label) = rest.strip_prefix('[')
            && let Some((caption, destination)) = label.split_once("](")
            && !caption.contains('[')
            && links
                .iter()
                .any(|span| *span == (start + offset + 1..start + offset + 1 + caption.len()))
            && let Some(end) = super::file_preview::markdown_destination_end(destination)
        {
            append(caption, offset + 1, style);
            rest = &destination[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
            && end > 0
        {
            append(
                &after[..end],
                offset + 1,
                Style {
                    bold: style.bold,
                    ..Style::color(CODE)
                },
            );
            rest = &after[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("**")
            && (bold || after.contains("**"))
        {
            bold = !bold;
            rest = after;
            continue;
        }
        let next = rest
            .char_indices()
            .skip(1)
            .find(|(index, _)| {
                let tail = &rest[*index..];
                tail.starts_with('`')
                    || (!links.is_empty() && tail.starts_with('['))
                    || tail.starts_with("**")
                    || mark(offset + index) != mark(offset)
            })
            .map_or(rest.len(), |(index, _)| index);
        append(&rest[..next], offset, style);
        rest = &rest[next..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str, width: usize, rest: usize) -> Vec<String> {
        let pad = vec![(' ', Style::PLAIN); rest];
        wrap(&cells(text, Style::PLAIN), width, &[], &pad)
            .iter()
            .map(|row| plain(row))
            .collect()
    }

    #[test]
    fn words_wrap_at_spaces_without_leading_blanks() {
        assert_eq!(
            rows("a thin binary and several crates.", 20, 0),
            ["a thin binary and", "several crates."]
        );
        assert_eq!(rows("abcdefghij", 4, 0), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn continuation_rows_keep_the_hanging_indent() {
        assert_eq!(
            rows("Agents    /agents /team /skills /reload-plugins", 30, 10),
            [
                "Agents    /agents /team",
                "          /skills",
                "          /reload-plugins"
            ]
        );
    }

    #[test]
    fn japanese_wraps_between_characters() {
        assert_eq!(rows("日本語の文章です", 6, 0), ["日本語", "の文章", "です"]);
        assert_eq!(rows("abc 日本語", 6, 0), ["abc 日", "本語"]);
    }

    #[test]
    fn labelled_notices_align_wrapped_lines_under_the_text() {
        let rows: Vec<_> = labelled("Stopped", Color::Red, "Check the key then send again", 20)
            .iter()
            .map(|row| plain(row))
            .collect();
        assert_eq!(
            rows,
            [
                "Stopped  Check the",
                "         key then",
                "         send again"
            ]
        );
    }

    #[test]
    fn markdown_lines_render_lists_code_and_emphasis() {
        let mut markdown = Markdown::default();
        let text = |markdown: &mut Markdown, line: &str, width| -> Vec<String> {
            markdown
                .rows(line, width, true)
                .iter()
                .map(|row| plain(row))
                .collect()
        };
        assert_eq!(text(&mut markdown, "## Summary", 40), ["Summary"]);
        assert_eq!(
            text(&mut markdown, "- uses `cargo test` for **all** checks", 16),
            ["• uses cargo", "  test for all", "  checks"]
        );
        assert_eq!(
            text(&mut markdown, "12. step one two", 10),
            ["12. step", "    one", "    two"]
        );
        assert_eq!(text(&mut markdown, "```rust", 40), ["```rust"]);
        assert_eq!(
            text(&mut markdown, "- not a list **inside** code", 10),
            ["- not a list **inside** code"]
        );
        assert_eq!(text(&mut markdown, "```", 40), ["```"]);
        assert_eq!(
            text(&mut markdown, "> quoted words here", 10),
            ["│ quoted", "│ words", "│ here"]
        );
        let styled = markdown.rows("use `x` now", 40, true);
        assert_eq!(styled[0][4], ('x', Style::color(CODE)));
        assert_eq!(text(&mut markdown, "a `b", 40), ["a `b"]);
        assert_eq!(
            text(&mut markdown, "call foo__bar__baz() and __init__", 60),
            ["call foo__bar__baz() and __init__"]
        );
        assert_eq!(
            text(&mut markdown, "**MAX__SIZE** is the limit", 60),
            ["MAX__SIZE is the limit"]
        );
    }

    #[test]
    fn japanese_punctuation_stays_with_its_phrase() {
        assert_eq!(rows("変更完了。次へ", 8, 0), ["変更完", "了。次へ"]);
        assert_eq!(rows("確認「成功」", 6, 0), ["確認", "「成", "功」"]);
    }

    #[test]
    fn reply_tables_keep_columns_aligned_through_wrapped_cells() {
        let mut md = Markdown::default();
        md.begin_reply();
        let rows = [
            "| 名前 | 結果 |",
            "| --- | --- |",
            "| **確認** | 成功しました |",
        ]
        .into_iter()
        .flat_map(|line| md.rows(line, 21, true))
        .collect::<Vec<_>>();
        assert!(rows.iter().all(|row| cells_width(row) == 21));
        assert_eq!(plain(&rows[0]), "● │ 名前   │ 結果   │");
        assert_eq!(plain(&rows[1]), "  ├────────┼────────┤");
        assert_eq!(plain(&rows[3]), "  │        │ ました │");
        assert_eq!(md.line("| a \\| b | c |", 32, true), ["  | a \\| b | c |"]);
    }

    #[test]
    fn a_measured_table_gives_its_room_to_the_columns_that_need_it() {
        let lines = [
            "| File | Change | Ok |",
            "|---|---|---|",
            "| `a.rs` | returns the largest value instead of failing | yes |",
        ];
        let render = |width| {
            let mut md = Markdown::default();
            let mut rows = Vec::new();
            for (index, line) in lines.iter().enumerate() {
                md.measure_table(&lines[index..], width);
                rows.extend(md.rows(line, width, true).iter().map(|row| plain(row)));
            }
            rows
        };
        assert_eq!(
            render(80),
            [
                "│ File │ Change                                       │ Ok  │",
                "├──────┼──────────────────────────────────────────────┼─────┤",
                "│ a.rs │ returns the largest value instead of failing │ yes │",
            ]
        );
        assert_eq!(
            render(40),
            [
                "│ File │ Change                  │ Ok  │",
                "├──────┼─────────────────────────┼─────┤",
                "│ a.rs │ returns the largest     │ yes │",
                "│      │ value instead of        │     │",
                "│      │ failing                 │     │",
            ]
        );
    }

    #[test]
    fn markdown_without_colour_keeps_every_marker() {
        let mut markdown = Markdown::default();
        let rows: Vec<_> = markdown
            .rows("- **bold** and `code` here", 14, false)
            .iter()
            .map(|row| plain(row))
            .collect();
        assert_eq!(rows, ["- **bold** and", "  `code` here"]);
    }

    #[test]
    fn struck_spans_drop_their_markers_and_keep_wrapping() {
        let mut markdown = Markdown::with_strike(true);
        let rows = markdown.rows("- keep ~~drop this~~ end", 14, true);
        let text: Vec<String> = rows.iter().map(|row| plain(row)).collect();
        assert_eq!(text, ["• keep drop", "  this end"]);
        assert!(rows[0].iter().any(|(ch, style)| *ch == 'd' && style.strike));
        assert!(rows[1].iter().any(|(ch, style)| *ch == 't' && style.strike));
        assert!(
            rows[1]
                .iter()
                .all(|(ch, style)| *ch != 'e' || !style.strike)
        );
        let mut off = Markdown::default();
        assert_eq!(plain(&off.rows("~~x~~", 20, true)[0]), "~~x~~");
    }

    #[test]
    fn linked_rows_wrap_a_reference_in_a_hyperlink_without_widening_it() {
        let row = cells("See #42 now", Style::color(Color::Cyan));
        let links = [(4..7, "https://example.com/42".to_owned())];
        let text = linked(&row, false, &links);
        assert_eq!(
            text,
            "See \x1b]8;;https://example.com/42\x1b\\#42\x1b]8;;\x1b\\ now"
        );
        assert_eq!(cells_width(&row), 11);
        assert!(linked(&row, true, &links).contains("\x1b]8;;https://example.com/42\x1b\\"));
        assert_eq!(styled(&row, false), "See #42 now");
    }
}
