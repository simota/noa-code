use super::text::{clip_with_ellipsis, colors_enabled, label, styled_label};
use super::theme;
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::Color;
use serde_json::Value;
use std::io::{self, Write};
use unicode_width::UnicodeWidthStr;

pub(super) fn enabled(width: usize) -> bool {
    width >= 42 && colors_enabled()
}

pub(super) fn badge(out: &mut impl Write, text: &str, background: Color) -> io::Result<()> {
    let ink = match background {
        Color::Rgb { r, g, b } => {
            299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) > 145000
        }
        Color::AnsiValue(n) if n >= 232 => n >= 246,
        Color::AnsiValue(n) if n >= 16 => {
            let n = u32::from(n - 16);
            3 * (n / 36) + 6 * (n / 6 % 6) + n % 6 >= 25
        }
        Color::White
        | Color::Yellow
        | Color::Cyan
        | Color::DarkCyan
        | Color::Green
        | Color::Grey => true,
        _ => false,
    };
    styled_label(
        out,
        text,
        if ink { Color::Black } else { Color::White },
        Some(background),
    )
}

fn cell(out: &mut impl Write, value: &str, width: usize, color: Color) -> io::Result<()> {
    let text = clip_with_ellipsis(value, width);
    label(out, &text, color)?;
    write!(out, "{}", " ".repeat(width.saturating_sub(text.width())))
}

pub(super) fn field_width(width: usize, commands: bool) -> usize {
    width.min(116)
        - 6
        - if commands && width >= 80 { 30 } else { 0 }
        - if width >= 96 { 25 } else { 0 }
}

pub(super) fn dashboard<W: Write>(
    out: &mut W,
    width: usize,
    title: &str,
    fields: &str,
    commands: bool,
) -> io::Result<()> {
    let width = width.min(116);
    let split = commands && width >= 80;
    let side = if split { 30 } else { 0 };
    let body = field_width(width, commands);
    let logo = [
        "██▄  ██  ▄███▄  ▄███▄",
        "███▄ ██ ██   ██ ██ ██",
        "██ ▀███ ██   ██ █████",
        "██  ▀██  ▀███▀  ██ ██",
    ];
    let border = |out: &mut W, left, mid, right| {
        let mut edge = format!("{left}{}", "─".repeat(width - side - 2));
        if split {
            edge.push(mid);
            edge.push_str(&"─".repeat(side - 1));
        }
        edge.push(right);
        label(out, &edge, Color::DarkCyan)?;
        writeln!(out)
    };
    border(out, '╭', '┬', '╮')?;
    let mut lines = fields.lines().filter(|s| !s.is_empty());
    let actions = [
        ("Commands", ""),
        ("/model", "Choose model"),
        ("/diff", "View edits"),
        ("/status", "Session info"),
        ("/help", "All commands"),
    ];
    let mut index = 0;
    loop {
        let field = if index == 0 {
            Some(title)
        } else {
            lines.next()
        };
        if field.is_none() && (!split || index >= actions.len()) {
            break;
        }
        label(out, "│  ", Color::DarkCyan)?;
        if width >= 96 {
            cell(
                out,
                logo.get(index).copied().unwrap_or_default(),
                25,
                [Color::Cyan, Color::Cyan, Color::Blue, Color::Magenta][index.min(3)],
            )?;
        }
        if index == 0 {
            badge(out, " ◆ ", theme::color(Color::Cyan))?;
            cell(out, &format!("  {title}"), body - 3, Color::Cyan)?;
        } else {
            let field = field.unwrap_or_default();
            let (name, value) = field.split_once("  ").unwrap_or(("", field));
            if name.is_empty() || name.width() > 10 {
                cell(out, field, body, Color::White)?;
            } else {
                cell(out, name, 11, Color::Grey)?;
                cell(out, value.trim_start(), body - 11, Color::White)?;
            }
        }
        if split {
            label(out, "  │  ", Color::DarkCyan)?;
            let (key, action) = actions.get(index).copied().unwrap_or_default();
            cell(
                out,
                key,
                10,
                if index == 0 {
                    Color::Cyan
                } else {
                    Color::Magenta
                },
            )?;
            cell(out, action, side - 15, Color::Grey)?;
        }
        label(out, "  │", Color::DarkCyan)?;
        writeln!(out)?;
        index += 1;
    }
    border(out, '╰', '┴', '╯')
}

pub(super) const INSPECTOR_WIDTH: usize = 34;

pub(super) fn show_inspector(width: usize, height: u16, input: &Value) -> bool {
    width >= 119
        && height >= 15
        && colors_enabled()
        && input["cost"]["requests"]
            .as_u64()
            .is_some_and(|count| count > 0)
}

pub(super) fn inspector(
    out: &mut impl Write,
    x: u16,
    height: u16,
    input: &Value,
) -> io::Result<()> {
    let cost = &input["cost"];
    let context = &input["context_window"];
    let model = input["model"]["id"]
        .as_str()
        .unwrap_or_default()
        .replace(char::is_control, " ");
    let count = |name: &str| {
        cost[name]
            .as_u64()
            .map_or_else(|| "—".into(), |n| n.to_string())
    };
    let added = cost["total_lines_added"].as_u64();
    let removed = cost["total_lines_removed"].as_u64();
    let usage = context["current_usage"].as_object();
    let cache = usage.and_then(|u| u.get("cache_read_input_tokens")?.as_u64());
    for row in 0..height {
        queue!(out, MoveTo(x + 1, row))?;
        label(out, "│  ", Color::DarkCyan)?;
        let (key, value) = match row {
            0 | 4 | 10 => {
                let title = match row {
                    0 => " Session ",
                    4 => " Tokens ",
                    _ => " Changes ",
                };
                badge(out, title, theme::color(Color::DarkCyan))?;
                label(
                    out,
                    &format!(" {}", "─".repeat(27 - title.width())),
                    Color::DarkCyan,
                )?;
                continue;
            }
            1 => ("Model", model.clone()),
            2 => ("Requests", count("requests")),
            5 => ("Input", count("total_input_tokens")),
            6 => ("Output", count("total_output_tokens")),
            7 if cache.is_some() => ("Last cache", cache.unwrap_or_default().to_string()),
            8 => {
                let Some(used) = context["used_percentage"].as_u64().filter(|v| *v <= 100) else {
                    continue;
                };
                let filled = (used as usize + 2) / 5;
                label(
                    out,
                    &"█".repeat(filled),
                    if used >= 90 {
                        Color::Red
                    } else if used >= 75 {
                        Color::Yellow
                    } else {
                        Color::Cyan
                    },
                )?;
                label(out, &"░".repeat(20 - filled), Color::DarkGrey)?;
                label(out, &format!("  {used}%"), Color::White)?;
                continue;
            }
            11 => ("Added", count("total_lines_added")),
            12 => ("Removed", count("total_lines_removed")),
            13 => {
                if let (Some(a), Some(r)) = (added, removed) {
                    let total = u128::from(a) + u128::from(r);
                    if let Some(plus) = (u128::from(a) * 28 + total / 2).checked_div(total) {
                        let plus = plus as usize;
                        label(out, &"━".repeat(plus), Color::Green)?;
                        label(out, &"━".repeat(28 - plus), Color::Red)?;
                    } else {
                        label(out, "No lines changed", Color::Grey)?;
                    }
                }
                continue;
            }
            _ => continue,
        };
        cell(out, key, 11, Color::Grey)?;
        cell(
            out,
            &value,
            18,
            match row {
                11 => Color::Green,
                12 => Color::Red,
                _ => Color::White,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::text::strip_terminal_escapes;

    #[test]
    fn inspector_uses_session_metrics_and_drops_control_characters() {
        let input = serde_json::json!({"model":{"id":"demo\nmodel"},"cost":{
            "requests":3, "total_lines_added":12,"total_lines_removed":4,
            "total_input_tokens":1250,"total_output_tokens":87
        },"context_window":{"used_percentage":25}});
        assert!(!show_inspector(118, 20, &input));
        assert!(!show_inspector(120, 14, &input));
        assert!(!show_inspector(120, 20, &Value::Null));
        let mut out = Vec::new();
        inspector(&mut out, 85, 15, &input).unwrap();
        let text = strip_terminal_escapes(&String::from_utf8(out).unwrap());
        for label in ["demo model", "1250", "87", "25%", "Added", "Removed"] {
            assert!(text.contains(label), "{text}");
        }
        assert_eq!(text.matches('█').count(), 5);
        assert_eq!(text.matches('━').count(), 28);
    }

    #[test]
    fn dashboard_fits_wide_glyphs_and_only_shows_available_commands() {
        for width in [42, 65, 79, 80, 100, 120] {
            for commands in [false, true] {
                let mut bytes = Vec::new();
                dashboard(
                    &mut bytes,
                    width,
                    "noa-code",
                    &format!("Workspace  {}\nAccess     read-only\n", "日本語".repeat(30)),
                    commands,
                )
                .unwrap();
                let view = strip_terminal_escapes(&String::from_utf8(bytes).unwrap());
                assert!(
                    view.lines().all(|line| line.width() == width.min(116)),
                    "{view}"
                );
                assert_eq!(view.contains("/diff"), commands && width >= 80);
                assert!(view.contains("read-only"));
            }
        }
    }
}
