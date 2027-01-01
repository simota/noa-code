use std::io::{self, IsTerminal, Write};

use crossterm::style::Color;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::render::{self, Cell, Style};
use super::{command_output, screen_reader, text};

const MAX_LABEL_WIDTH: usize = 32;
const MAX_HEADING_WIDTH: usize = 60;

pub(crate) fn print_report(title: Option<&str>, body: &str) -> io::Result<()> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    if !stdout.is_terminal() || screen_reader::enabled() {
        if let Some(title) = new_title(title, body) {
            writeln!(out, "{title}")?;
        }
        return writeln!(out, "{}", text::safe_text(body));
    }
    drop(out);
    if command_output::print_report(title, &text::safe_text(body))? {
        return Ok(());
    }
    let mut out = stdout.lock();
    let width = usize::from(super::prompt_size().0.saturating_sub(1).max(1));
    let color = text::colors_enabled();
    for row in report_rows(title, &text::safe_text(body), width) {
        writeln!(out, "{}", render::styled(&row, color))?;
    }
    out.flush()
}

pub(super) fn new_title<'a>(title: Option<&'a str>, body: &str) -> Option<&'a str> {
    title.filter(|title| body.lines().next() != Some(*title))
}

pub(crate) fn eprint_wrapped(message: &str) {
    if command_output::is_capturing() {
        eprintln!("{message}");
        return;
    }
    for line in render::paragraph(message, render::columns()) {
        eprintln!("{line}");
    }
}

pub(super) fn report_rows(title: Option<&str>, body: &str, width: usize) -> Vec<Vec<Cell>> {
    let heading = Style {
        color: Some(Color::Cyan),
        bold: true,
        ..Style::PLAIN
    };
    let mut lines: Vec<&str> = body.lines().map(str::trim_end).collect();
    if let Some(title) = title {
        if lines.first() == Some(&title) {
            lines.remove(0);
        }
        lines.insert(0, title);
    }
    let mut rows = vec![Vec::new()];
    for (index, line) in lines.iter().enumerate() {
        if line.is_empty() {
            if rows.last().is_some_and(|row| !row.is_empty()) {
                rows.push(Vec::new());
            }
            continue;
        }
        let first = index == 0 && title.is_some();
        if first || is_heading(line, lines.get(index + 1).copied()) {
            if rows.last().is_some_and(|row| !row.is_empty()) {
                rows.push(Vec::new());
            }
            rows.extend(render::wrap(&render::cells(line, heading), width, &[], &[]));
            continue;
        }
        rows.extend(line_rows(line, width));
    }
    while rows.last().is_some_and(Vec::is_empty) && rows.len() > 1 {
        rows.pop();
    }
    rows
}

pub(super) fn line_rows(line: &str, width: usize) -> Vec<Vec<Cell>> {
    let indent = line.len() - line.trim_start().len();
    let column = value_column(line)
        .filter(|column| column * 2 <= width)
        .unwrap_or(indent + 2);
    let hang = vec![(' ', Style::PLAIN); column];
    let lead = vec![(' ', Style::PLAIN); indent];
    let cells = render::cells(line.trim_start(), Style::PLAIN);
    let value = &cells[cells.len().min(prefix_len(&cells, column - indent))..];
    if column * 2 <= width && !value.iter().any(|(ch, _)| *ch == ' ') {
        break_in_place(&cells, width, &lead, &hang)
    } else {
        render::wrap(&cells, width, &lead, &hang)
    }
}

fn is_heading(line: &str, next: Option<&str>) -> bool {
    next.is_some_and(|next| !next.trim().is_empty())
        && !line.starts_with([' ', '-', '/', '•'])
        && !line.ends_with(['.', ',', ';'])
        && !line.contains(": ")
        && !line.contains("  ")
        && line.width() <= MAX_HEADING_WIDTH
}

fn value_column(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start().len();
    let rest = &line[indent..];
    if let Some(item) = rest.strip_prefix("- ") {
        return Some(indent + 2 + leading_spaces(item));
    }
    let colon = (!rest.ends_with('.'))
        .then(|| rest.find(": "))
        .flatten()
        .filter(|&end| !rest[..end].contains(':') && rest[..end].width() <= MAX_LABEL_WIDTH)
        .map(|end| end + 1);
    let gap = rest
        .find("  ")
        .filter(|&end| end > 0 && rest[..end].width() <= MAX_LABEL_WIDTH);
    let end = match (colon, gap) {
        (Some(colon), Some(gap)) => colon.min(gap),
        (colon, gap) => colon.or(gap)?,
    };
    let spaces = leading_spaces(&rest[end..]);
    (end + spaces < rest.len()).then(|| indent + rest[..end].width() + spaces)
}

fn leading_spaces(text: &str) -> usize {
    text.len() - text.trim_start_matches(' ').len()
}

fn prefix_len(cells: &[Cell], columns: usize) -> usize {
    let mut used = 0;
    cells
        .iter()
        .take_while(|(ch, _)| {
            used += ch.width().unwrap_or(0);
            used <= columns
        })
        .count()
}

fn break_in_place(cells: &[Cell], width: usize, lead: &[Cell], hang: &[Cell]) -> Vec<Vec<Cell>> {
    let mut rows = Vec::new();
    let mut row = lead.to_vec();
    for &cell in cells {
        if render::cells_width(&row) + cell.0.width().unwrap_or(0) > width
            && render::cells_width(&row) > render::cells_width(hang)
        {
            rows.push(std::mem::replace(&mut row, hang.to_vec()));
        }
        row.push(cell);
    }
    rows.push(row);
    rows
}
