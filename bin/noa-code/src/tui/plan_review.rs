use super::dialog::read_terminal_line;
use super::input_mode::InputMode;
use super::menu::selected_text;
use super::prompt_keys::cycle_permission_key;
use super::terminal_events as event;
use super::text::{clip_with_ellipsis, safe_text};
use crossterm::cursor::{MoveToColumn, MoveUp};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{self, Clear, ClearType};
use crossterm::{execute, queue};
use std::io::{self, Write};

#[derive(Clone, Copy)]
pub(crate) enum PlanChoice {
    ClearContext,
    Fast,
    Manual,
    Feedback,
    Edit,
    Cancel,
}

pub(crate) fn review_plan(
    plan: &str,
    fast_action: &str,
    show_context_clear: bool,
    rich: bool,
) -> io::Result<PlanChoice> {
    let newline = if rich { "\r\n" } else { "\n" };
    let mut choices = Vec::with_capacity(4);
    if show_context_clear {
        choices.push((
            PlanChoice::ClearContext,
            format!("Approve and clear context, then {fast_action}"),
        ));
    }
    choices.extend([
        (PlanChoice::Fast, format!("Approve and {fast_action}")),
        (PlanChoice::Manual, "Approve and ask before edits".into()),
        (PlanChoice::Feedback, "Keep planning".into()),
    ]);
    let plan = safe_text(plan).replace('\n', newline);
    print!("Proposed plan{newline}{plan}{newline}{newline}");
    if !rich {
        for (index, (_, label)) in choices.iter().enumerate() {
            println!("{}. {label}", index + 1);
        }
        print!(
            "Choose 1–{}, e to edit, or Enter to cancel: ",
            choices.len()
        );
        io::stdout().flush()?;
        let mut reply = String::new();
        read_terminal_line(&io::stdin(), &mut reply)?;
        let reply = reply.trim();
        return Ok(if reply == "e" {
            PlanChoice::Edit
        } else {
            reply
                .parse::<usize>()
                .ok()
                .and_then(|number| number.checked_sub(1))
                .and_then(|index| choices.get(index))
                .map_or(PlanChoice::Cancel, |(choice, _)| *choice)
        });
    }

    let _mode = InputMode::enter()?;
    print!("↑↓ choose  ·  Enter select  ·  Ctrl+G edit  ·  Esc cancel{newline}");
    let mut selected = 0;
    loop {
        let width = terminal::size().map_or(80, |(width, _)| usize::from(width).saturating_sub(1));
        let mut out = io::stdout().lock();
        for (index, (_, label)) in choices.iter().enumerate() {
            let mark = if selected == index { ">" } else { " " };
            queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine))?;
            let choice = format!("{}. {label}", index + 1);
            write!(
                out,
                "{mark} {}{newline}",
                selected_text(
                    &clip_with_ellipsis(&choice, width.saturating_sub(2).max(1)),
                    selected == index
                )
            )?;
        }
        out.flush()?;
        drop(out);
        loop {
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if cycle_permission_key(key) {
                return Ok(PlanChoice::Fast);
            }
            match key.code {
                KeyCode::Enter => return Ok(choices[selected].0),
                KeyCode::Char(number @ '1'..='4') if key.modifiers.is_empty() => {
                    if let Some((choice, _)) = choices.get(number as usize - '1' as usize) {
                        return Ok(*choice);
                    }
                    continue;
                }
                KeyCode::Char('g') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(PlanChoice::Edit);
                }
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(PlanChoice::Cancel);
                }
                KeyCode::Esc => return Ok(PlanChoice::Cancel),
                KeyCode::Up => selected = (selected + choices.len() - 1) % choices.len(),
                KeyCode::Down => selected = (selected + 1) % choices.len(),
                _ => continue,
            }
            execute!(io::stdout(), MoveUp(choices.len() as u16))?;
            break;
        }
    }
}
