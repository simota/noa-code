use std::borrow::Cow;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{execute, queue};
use noa_code_core::{Block, Message, Role};

use super::terminal_events as event;
use super::{InputMode, clip_with_ellipsis, safe_text};

mod clipboard;
pub(super) use clipboard::{read_image, send_to_clipboard};

pub const HEADLESS: &str = "/copy isn't available in this environment.";
const EMPTY: &str = "There are no assistant responses to copy.";
const ALWAYS_FULL_RESPONSE: &str = "Always copy full response";

pub fn run(
    history: &[Message],
    argument: &str,
    cwd: &Path,
    rich: bool,
    preference: Option<&crate::settings::Settings>,
) -> io::Result<()> {
    let Some(index) = parse_index(argument) else {
        println!("Use /copy [N] with a positive response number.");
        return Ok(());
    };
    let Some(reply) = response(history, index) else {
        if index == 0 {
            println!("{EMPTY}");
        } else {
            println!("There is no assistant response numbered {}.", index + 1);
        }
        return Ok(());
    };
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        println!("{HEADLESS}");
        return Ok(());
    }
    let mut options = vec![Selection {
        label: "Full response".into(),
        text: Cow::Borrowed(&reply),
    }];
    options.extend(extract_blocks(&reply));
    let full_response = preference.is_some_and(crate::settings::Settings::copy_full_response);
    let always = remember_full_response(&mut options, preference.is_some());
    let action = if picks_full_response(options.len(), full_response) {
        Some(CopyAction::Clipboard(0))
    } else if rich {
        choose(&options)?
    } else {
        choose_line(&options)?
    };
    let action = match (action, always, preference) {
        (Some(CopyAction::Clipboard(index)), Some(always), Some(settings)) if index == always => {
            settings.save_copy_full_response(true)?;
            Some(CopyAction::Clipboard(0))
        }
        (action, _, _) => action,
    };
    match action {
        Some(CopyAction::Clipboard(index)) => {
            let stdout = io::stdout();
            let mut out = stdout.lock();
            let destination = send_to_clipboard(&mut out, &options[index].text)?;
            writeln!(out, "Selection sent to {destination}.")?;
            out.flush()
        }
        Some(CopyAction::Save(index)) => save(cwd, &options[index].text, rich),
        None => Ok(()),
    }
}

fn picks_full_response(options: usize, full_response: bool) -> bool {
    full_response || options == 1
}

fn remember_full_response(options: &mut Vec<Selection<'_>>, offered: bool) -> Option<usize> {
    if !offered || options.len() == 1 {
        return None;
    }
    let text = options[0].text.clone();
    options.push(Selection {
        label: ALWAYS_FULL_RESPONSE.into(),
        text,
    });
    Some(options.len() - 1)
}

fn parse_index(argument: &str) -> Option<usize> {
    if argument.is_empty() {
        Some(0)
    } else {
        argument.parse::<usize>().ok()?.checked_sub(1)
    }
}

pub(super) fn response(history: &[Message], index: usize) -> Option<String> {
    history
        .iter()
        .rev()
        .filter(|message| {
            message.role == Role::Assistant
                && message
                    .blocks
                    .iter()
                    .any(|block| matches!(block, Block::Text(text) if !text.trim().is_empty()))
        })
        .nth(index)
        .map(|message| noa_code_agent::response_text(&message.blocks))
}

struct Selection<'a> {
    label: String,
    text: Cow<'a, str>,
}

fn extract_blocks(mut markdown: &str) -> Vec<Selection<'_>> {
    let mut selections = Vec::new();
    while !markdown.is_empty() {
        let (line, rest) = next_line(markdown);
        if let Some((indent, marker, count, info)) = fence(line)
            && (marker == '~' || !info.contains('`'))
        {
            markdown = rest;
            let mut text = String::new();
            while !markdown.is_empty() {
                let (line, rest) = next_line(markdown);
                markdown = rest;
                if fence(line).is_some_and(|(_, close, length, tail)| {
                    close == marker && length >= count && tail.is_empty()
                }) {
                    break;
                }
                let spaces = line
                    .bytes()
                    .take(indent)
                    .take_while(|&ch| ch == b' ')
                    .count();
                text.push_str(&line[spaces..]);
            }
            if !text.is_empty() {
                let label = info.split_whitespace().next().map_or_else(
                    || "Code block".to_owned(),
                    |language| format!("Code block · {language}"),
                );
                selections.push(Selection {
                    label,
                    text: Cow::Owned(text),
                });
            }
        } else if let Some(line) = quote(line) {
            let mut text = line.to_owned();
            markdown = rest;
            while !markdown.is_empty() {
                let (line, rest) = next_line(markdown);
                let Some(line) = quote(line) else {
                    break;
                };
                text.push_str(line);
                markdown = rest;
            }
            if !text.trim().is_empty() {
                selections.push(Selection {
                    label: "Blockquote".into(),
                    text: Cow::Owned(text),
                });
            }
        } else {
            markdown = rest;
        }
    }
    selections
}

fn next_line(text: &str) -> (&str, &str) {
    text.find('\n')
        .map_or((text, ""), |end| text.split_at(end + 1))
}

fn after_indent(line: &str) -> Option<(usize, &str)> {
    let content = line.trim_start_matches(' ');
    let indent = line.len() - content.len();
    (indent <= 3).then_some((indent, content))
}

fn fence(line: &str) -> Option<(usize, char, usize, &str)> {
    let (indent, content) = after_indent(line)?;
    let marker = content
        .chars()
        .next()
        .filter(|ch| matches!(ch, '`' | '~'))?;
    let count = content.bytes().take_while(|&ch| ch == marker as u8).count();
    (count >= 3).then(|| (indent, marker, count, content[count..].trim()))
}

fn quote(line: &str) -> Option<&str> {
    let body = after_indent(line)?.1.strip_prefix('>')?;
    Some(body.strip_prefix([' ', '\t']).unwrap_or(body))
}

enum CopyAction {
    Clipboard(usize),
    Save(usize),
}

fn choose_line(options: &[Selection<'_>]) -> io::Result<Option<CopyAction>> {
    for (index, option) in options.iter().enumerate() {
        println!("{}. {}", index + 1, caption(option, 76));
    }
    loop {
        print!("Copy a number, or save with w NUMBER (Enter cancels): ");
        io::stdout().flush()?;
        let mut line = String::new();
        super::read_terminal_line(&io::stdin(), &mut line)?;
        let line = line.trim();
        if line.is_empty() {
            return Ok(None);
        }
        let (save, number) = line
            .strip_prefix("w ")
            .map_or((false, line), |n| (true, n.trim()));
        if let Some(index) = parse_index(number).filter(|_| !number.is_empty())
            && index < options.len()
        {
            return Ok(Some(if save {
                CopyAction::Save(index)
            } else {
                CopyAction::Clipboard(index)
            }));
        }
        println!("Choose an item from 1 to {}.", options.len());
    }
}

pub(super) struct Screen;

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), Show, LeaveAlternateScreen);
    }
}

fn choose(options: &[Selection<'_>]) -> io::Result<Option<CopyAction>> {
    let _mode = InputMode::enter()?;
    let _screen = Screen;
    execute!(io::stdout(), EnterAlternateScreen, Hide)?;
    let stdout = io::stdout();
    let mut selected = 0usize;
    loop {
        let (columns, rows) = terminal::size().unwrap_or((80, 24));
        let visible = usize::from(rows.saturating_sub(2).max(1));
        let width = usize::from(columns.saturating_sub(4));
        let start = selected.saturating_sub(visible - 1);
        {
            let mut out = super::frame::begin()?;
            queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
            write!(
                out,
                "{}",
                clip_with_ellipsis("Enter copy · w save · Esc cancel", width)
            )?;
            for (index, option) in options.iter().enumerate().skip(start).take(visible) {
                let pointer = if index == selected { ">" } else { " " };
                write!(
                    out,
                    "\r\n{pointer} {}",
                    super::selected_text(&caption(option, width), index == selected)
                )?;
            }
            super::frame::present(out, stdout.lock())?;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match key.code {
            KeyCode::Up | KeyCode::BackTab => {
                selected = selected.checked_sub(1).unwrap_or(options.len() - 1);
            }
            KeyCode::Down | KeyCode::Tab => selected = (selected + 1) % options.len(),
            KeyCode::Enter => return Ok(Some(CopyAction::Clipboard(selected))),
            KeyCode::Char('w') if key.modifiers.is_empty() => {
                return Ok(Some(CopyAction::Save(selected)));
            }
            KeyCode::Esc => return Ok(None),
            KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                return Ok(None);
            }
            _ => {}
        }
    }
}

fn caption(selection: &Selection<'_>, width: usize) -> String {
    let preview = selection
        .text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    clip_with_ellipsis(
        &safe_text(&format!("{}  {}", selection.label, preview)).replace('\t', " "),
        width,
    )
}

fn save(cwd: &Path, text: &str, rich: bool) -> io::Result<()> {
    println!("Save to a new file (empty cancels).");
    let Some(path) = crate::terminal_reply(&io::stdin(), rich)? else {
        return Ok(());
    };
    let path = path.trim();
    if path.is_empty() {
        return Ok(());
    }
    let destination = cwd.join(path);
    crate::sessions::write_private(&destination, text)?;
    println!(
        "Saved selection to {}.",
        safe_text(&destination.display().to_string())
    );
    Ok(())
}

pub(super) fn send_osc52(out: &mut impl Write, text: &str) -> io::Result<()> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = Vec::with_capacity(text.len().div_ceil(3) * 4);
    for bytes in text.as_bytes().chunks(3) {
        let a = bytes[0];
        let b = bytes.get(1).copied().unwrap_or(0);
        let c = bytes.get(2).copied().unwrap_or(0);
        encoded.extend([
            ALPHABET[usize::from(a >> 2)],
            ALPHABET[usize::from((a & 3) << 4 | b >> 4)],
            if bytes.len() >= 2 {
                ALPHABET[usize::from((b & 15) << 2 | c >> 6)]
            } else {
                b'='
            },
            if bytes.len() == 3 {
                ALPHABET[usize::from(c & 63)]
            } else {
                b'='
            },
        ]);
    }
    out.write_all(b"\x1b]52;c;")?;
    out.write_all(&encoded)?;
    out.write_all(b"\x07")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_full_response_setting_skips_the_picker_when_code_blocks_exist() {
        assert!(!picks_full_response(3, false));
        assert!(picks_full_response(3, true));
        assert!(picks_full_response(1, false));
    }

    #[test]
    fn the_picker_offers_always_copy_full_response_after_the_code_blocks() {
        let reply = "Intro\n```\nlet x = 1;\n```\n";
        let mut options = vec![Selection {
            label: "Full response".into(),
            text: Cow::Borrowed(reply),
        }];
        options.extend(extract_blocks(reply));
        let always = remember_full_response(&mut options, true).unwrap();
        assert_eq!(always, 2);
        assert_eq!(options[always].label, ALWAYS_FULL_RESPONSE);
        assert_eq!(options[always].text, reply);
        let mut single = vec![Selection {
            label: "Full response".into(),
            text: Cow::Borrowed(reply),
        }];
        assert_eq!(remember_full_response(&mut single, true), None);
        let mut unoffered: Vec<_> = extract_blocks(reply);
        unoffered.push(Selection {
            label: "Full response".into(),
            text: Cow::Borrowed(reply),
        });
        assert_eq!(remember_full_response(&mut unoffered, false), None);
    }

    #[test]
    fn indexes_text_answers_in_reverse_without_counting_user_or_tool_only_messages() {
        let history = [
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("First\n".into()), Block::Text("**raw**".into())],
            },
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Question".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Latest".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::ToolCall {
                    id: "read".into(),
                    name: "read".into(),
                    input: json!({}),
                }],
            },
        ];
        assert_eq!(
            response(&history, parse_index("").unwrap()).as_deref(),
            Some("Latest")
        );
        assert_eq!(
            response(&history, parse_index("2").unwrap()).as_deref(),
            Some("First\n**raw**")
        );
        assert!(response(&history, 2).is_none());
        assert!(parse_index("0").is_none());
    }

    #[test]
    fn extracts_fences_and_quotes_without_interpreting_code_as_markdown() {
        let options = extract_blocks(concat!(
            "A response\n",
            "  ````rust\n",
            "  > code, not a quotation\n",
            "  ```\n",
            "  ````\n",
            "> Quoted\n",
            "> **verbatim**\n",
            "\n",
            "~~~\n",
            "last line"
        ));
        assert_eq!(
            options
                .iter()
                .map(|item| (item.label.as_str(), item.text.as_ref()))
                .collect::<Vec<_>>(),
            [
                ("Code block · rust", "> code, not a quotation\n```\n"),
                ("Blockquote", "Quoted\n**verbatim**\n"),
                ("Code block", "last line"),
            ]
        );
    }

    #[test]
    fn clipboard_sequences_encode_utf8_and_cannot_embed_terminal_commands() {
        let mut out = Vec::new();
        send_osc52(&mut out, "日本語!").unwrap();
        assert_eq!(out, b"\x1b]52;c;5pel5pys6KqeIQ==\x07");

        let mut out = Vec::new();
        send_osc52(&mut out, "\x1b\x07").unwrap();
        assert_eq!(out, b"\x1b]52;c;Gwc=\x07");
    }
}
