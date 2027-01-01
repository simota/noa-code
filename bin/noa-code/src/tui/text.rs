use super::{command_output, render, screen_reader, theme};
use crossterm::queue;
use crossterm::style::{Color, ResetColor, SetBackgroundColor, SetForegroundColor};
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub(crate) const OPEN_PROGRAM: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

pub(super) fn env_is_set(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| !value.is_empty())
}

pub(crate) fn in_tmux() -> bool {
    env_is_set("TMUX")
}

pub(super) fn tmux_passthrough(sequence: &str) -> String {
    format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
}

pub(super) fn dumb_terminal() -> bool {
    std::env::var_os("TERM").is_some_and(|term| term == "dumb")
}

pub(crate) fn available() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && io::stderr().is_terminal()
        && !dumb_terminal()
}

pub(crate) fn strip_terminal_escapes(text: &str) -> String {
    let mut result = String::new();
    let mut characters = text.chars();
    while let Some(character) = characters.next() {
        let escape = match character {
            '\x1b' => characters.next(),
            '\u{9b}' => Some('['),
            '\u{9d}' => Some(']'),
            '\u{90}' | '\u{98}' | '\u{9e}' | '\u{9f}' => Some('P'),
            _ => {
                result.push(character);
                continue;
            }
        };
        match escape {
            Some('[') => {
                characters.by_ref().find(|byte| ('@'..='~').contains(byte));
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                let mut escape = false;
                for character in characters.by_ref() {
                    if matches!(character, '\x07' | '\u{9c}') || escape && character == '\\' {
                        break;
                    }
                    escape = character == '\x1b';
                }
            }
            Some(' '..='/') => {
                characters.by_ref().find(|byte| ('0'..='~').contains(byte));
            }
            _ => {}
        }
    }
    result
}

pub(crate) fn result_location(path: &Path, workspace: &Path) -> String {
    if command_output::is_capturing() {
        location(path, workspace)
    } else {
        safe_text(&path.to_string_lossy())
    }
}

fn path_inside<'a>(path: &'a Path, folder: &Path) -> Option<&'a Path> {
    path.strip_prefix(folder)
        .ok()
        .filter(|rest| !rest.as_os_str().is_empty())
}

pub(crate) fn home_location(path: &Path) -> String {
    let home = std::env::home_dir().filter(|home| home.is_absolute() && home.parent().is_some());
    match home.as_deref().and_then(|home| path_inside(path, home)) {
        Some(rest) => format!("~/{}", safe_text(&rest.to_string_lossy())),
        None => safe_text(&path.to_string_lossy()),
    }
}

pub(crate) fn location(path: &Path, workspace: &Path) -> String {
    if let Some(rest) = path_inside(path, workspace) {
        return safe_text(&rest.to_string_lossy());
    }
    home_location(path)
}

#[test]
fn locations_are_relative_to_the_workspace_or_home() {
    let home = std::env::home_dir().unwrap();
    let workspace = home.join("work/app");
    let shown = |path: &Path| location(path, &workspace);
    assert_eq!(shown(&workspace.join("notes/a.md")), "notes/a.md");
    assert_eq!(
        shown(&home.join(".claude/CLAUDE.md")),
        "~/.claude/CLAUDE.md"
    );
    assert_eq!(shown(Path::new("/srv/a.md")), "/srv/a.md");
    assert_eq!(shown(&home), home.display().to_string());
}

pub(crate) fn safe_text(text: &str) -> String {
    text.chars()
        .filter(|&ch| ch == '\n' || ch == '\t' || !ch.is_control())
        .collect()
}

pub(crate) fn safe_line(text: &str) -> String {
    safe_text(text).replace(['\n', '\t'], " ")
}

pub(crate) fn typed_yes(reply: &str) -> bool {
    let reply = reply.trim();
    reply.eq_ignore_ascii_case("y") || reply.eq_ignore_ascii_case("yes")
}

pub(crate) fn typed_no(reply: &str) -> bool {
    let reply = reply.trim();
    reply.eq_ignore_ascii_case("n") || reply.eq_ignore_ascii_case("no")
}

#[test]
fn only_y_and_yes_in_any_case_approve() {
    for reply in ["y", "Y", "yes", "YES", " Yes\n"] {
        assert!(typed_yes(reply), "{reply:?}");
    }
    for reply in [
        "",
        "n",
        "no",
        "ye",
        "yep",
        "yes please",
        "auto",
        "true",
        "1",
    ] {
        assert!(!typed_yes(reply), "{reply:?}");
    }
}

pub(crate) fn one_line(text: &str) -> String {
    safe_text(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn one_line_text_has_no_gap_where_a_control_character_was() {
    assert_eq!(one_line(" a \u{7} b\n\tc "), "a b c");
}

#[test]
fn key_hints_keep_the_first_and_last_actions_when_space_runs_out() {
    let hint = "Enter selects · Tab next · n notes · Esc cancels";
    assert_eq!(fit_hint(hint, 60), hint);
    assert_eq!(fit_hint(hint, 39), "Enter selects · Tab next · Esc cancels");
    assert_eq!(fit_hint(hint, 27), "Enter selects · Esc cancels");
    assert_eq!(fit_hint(hint, 20), "Enter selects · Esc…");
}

pub(crate) fn wrap_hint(hint: &str, width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for part in hint.split(" · ") {
        match rows.last_mut() {
            Some(row) if row.width() + 3 + part.width() <= width => {
                row.push_str(" · ");
                row.push_str(part);
            }
            _ if part.width() <= width => rows.push(part.to_owned()),
            _ => rows.extend(render::paragraph(part, width)),
        }
    }
    rows
}

#[test]
fn wrapped_hints_keep_each_key_with_its_action() {
    let hint = "Enter resume · Ctrl+B current branch · Esc cancel";
    assert_eq!(
        wrap_hint(hint, 30),
        ["Enter resume", "Ctrl+B current branch", "Esc cancel"]
    );
    assert_eq!(
        wrap_hint(hint, 36),
        ["Enter resume · Ctrl+B current branch", "Esc cancel"]
    );
    assert_eq!(wrap_hint("one two three", 8), ["one two", "three"]);
}

pub(crate) fn fit_hint(hint: &str, width: usize) -> String {
    let mut parts: Vec<_> = hint.split(" · ").collect();
    while parts.len() > 2 && parts.join(" · ").width() > width {
        parts.remove(parts.len() - 2);
    }
    clip_with_ellipsis(&parts.join(" · "), width)
}

pub(crate) fn label(output: &mut impl Write, text: &str, color: Color) -> io::Result<()> {
    label_in_color(output, text, theme::color(color))
}

pub(super) fn label_in_color(output: &mut impl Write, text: &str, color: Color) -> io::Result<()> {
    styled_label(output, text, color, None)
}

pub(crate) fn colors_enabled() -> bool {
    !screen_reader::enabled() && std::env::var_os("NO_COLOR").is_none()
}

pub(crate) fn write_message_text(out: &mut impl Write, text: &str, shell: bool) -> io::Result<()> {
    if io::stdout().is_terminal()
        && colors_enabled()
        && let Some(background) = theme::message_background(shell)
    {
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                writeln!(out)?;
            }
            let (body, carriage_return) = line
                .strip_suffix('\r')
                .map_or((line, ""), |body| (body, "\r"));
            styled_label(out, body, theme::color(Color::White), Some(background))?;
            write!(out, "{carriage_return}")?;
        }
        Ok(())
    } else {
        write!(out, "{text}")
    }
}

pub(super) fn styled_label(
    output: &mut impl Write,
    text: &str,
    foreground: Color,
    background: Option<Color>,
) -> io::Result<()> {
    if colors_enabled() {
        queue!(output, SetForegroundColor(foreground))?;
        if let Some(background) = background {
            queue!(output, SetBackgroundColor(background))?;
        }
        write!(output, "{text}")?;
        queue!(output, ResetColor)
    } else {
        write!(output, "{text}")
    }
}

pub(crate) fn clip_with_ellipsis(text: &str, width: usize) -> String {
    if width == 0 || text.width() <= width {
        clip(text, width)
    } else {
        format!("{}…", clip(text, width - 1))
    }
}

pub(super) fn clip(text: &str, width: usize) -> String {
    let mut remaining = width;
    text.chars()
        .take_while(|ch| {
            if let Some(next) = remaining.checked_sub(ch.width().unwrap_or(0)) {
                remaining = next;
                true
            } else {
                false
            }
        })
        .collect()
}
