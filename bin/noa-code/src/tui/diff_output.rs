use super::text::{colors_enabled, label, safe_text};
use super::{diff_panel, render};
use crossterm::style::Color;
use crossterm::terminal;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

pub(crate) fn show_diff(cwd: &Path) {
    let diff = match crate::review::repository_diff(cwd) {
        Ok(diff) => diff,
        Err(error) => {
            eprintln!("Cannot show changes: {error}");
            return;
        }
    };
    if diff.trim().is_empty() {
        println!("No changes against HEAD");
        return;
    }
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = diff_panel::write_diff(
        &mut out,
        &diff,
        stdout.is_terminal() && colors_enabled(),
        false,
        "\n",
    );
    let _ = out.flush();
}

pub(crate) fn show_edit_diff(path: &Path, diff: &str, rejected: bool) {
    let stderr = io::stderr();
    let colored = stderr.is_terminal() && colors_enabled();
    let line_end = if terminal::is_raw_mode_enabled().unwrap_or_default() {
        "\r\n"
    } else {
        "\n"
    };
    let _ = write_edit_diff(
        &mut stderr.lock(),
        path,
        diff,
        (colored, rejected),
        line_end,
    );
}

pub(super) fn write_edit_diff(
    out: &mut impl Write,
    path: &Path,
    diff: &str,
    (colored, rejected): (bool, bool),
    line_end: &str,
) -> io::Result<()> {
    let path = safe_text(&path.to_string_lossy()).replace(['\n', '\t'], " ");
    if rejected {
        write!(out, "Edit rejected for {path}{line_end}")?;
    } else {
        write!(out, "Proposed changes to {path}{line_end}")?;
    }
    if !rejected || colored {
        diff_panel::write_diff(out, diff, colored, rejected, line_end)?;
    }
    Ok(())
}

pub(crate) fn show_approval_request(lines: &[String], diff: Option<&str>) {
    let mut stderr = io::stderr().lock();
    let colored = colors_enabled();
    let width = render::columns().saturating_sub(1).max(1);
    let _ = write_approval_request(&mut stderr, lines, diff, (width, colored));
}

pub(super) fn write_approval_request(
    out: &mut impl Write,
    lines: &[String],
    diff: Option<&str>,
    (width, colored): (usize, bool),
) -> io::Result<()> {
    let indent = render::cells("  ", render::Style::PLAIN);
    for line in lines {
        let text = render::cells(&safe_text(line), render::Style::PLAIN);
        for row in render::wrap(&text, width, &[], &indent) {
            write!(out, "{}\r\n", render::plain(&row))?;
        }
    }
    match diff {
        Some("") => {
            label(out, "No changes", Color::Grey)?;
            write!(out, "\r\n")
        }
        Some(diff) => {
            diff_panel::write_wrapped_diff(out, diff, (colored, false), "\r\n", Some(width))
        }
        None => Ok(()),
    }
}
