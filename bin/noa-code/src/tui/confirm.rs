use super::agent_view;
use super::dialog::read_terminal_line;
use super::menu::{MenuBindings, select_menu_item, select_menu_item_in};
use super::text::safe_text;
use crossterm::terminal;
use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

pub(crate) fn confirm_background(stops: &BTreeMap<String, String>, rich: bool) -> io::Result<bool> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Ok(false);
    }
    let mut title = String::from("Background this session?\nThese tasks will stop:");
    let visible = terminal::size().map_or(8, |(_, rows)| usize::from(rows).saturating_sub(5));
    for label in stops.values().take(visible) {
        title.push_str("\n  ");
        title.push_str(&safe_text(
            &label.split_whitespace().collect::<Vec<_>>().join(" "),
        ));
    }
    if stops.len() > visible {
        title.push_str(&format!("\n  {} more (see /tasks)", stops.len() - visible));
    }
    if rich {
        return Ok(select_menu_item_in(
            (&title, None),
            &[("Stay", false), ("Background", false)],
            true,
            0,
            MenuBindings::Confirmation,
        )?
        .is_some_and(|(index, _)| index == 1));
    }
    eprint!("{title}\nType background to continue, or Enter to stay: ");
    io::stderr().flush()?;
    let mut reply = String::new();
    read_terminal_line(&io::stdin(), &mut reply)?;
    Ok(reply.trim() == "background")
}

pub(crate) fn confirm_code_mode(rich: bool) -> io::Result<bool> {
    let title = "Turn on Code Mode (experimental)?\nClaude writes JavaScript that calls the session's tools. This session can then be resumed only with Code Mode on.";
    if rich {
        return Ok(select_menu_item_in(
            (title, None),
            &[("Yes, turn on Code Mode", false), ("No", false)],
            true,
            0,
            MenuBindings::Confirmation,
        )?
        .is_some_and(|(index, _)| index == 0));
    }
    eprint!("{title}\nType yes to turn on Code Mode, or Enter to continue without it: ");
    io::stderr().flush()?;
    let mut answer = String::new();
    read_terminal_line(&io::stdin(), &mut answer)?;
    Ok(answer.trim() == "yes")
}

pub(crate) fn confirm_development_channels(
    entries: &[crate::mcp::channels::Entry],
    rich: bool,
) -> io::Result<bool> {
    let mut title = String::from("Enable development MCP channels?");
    for entry in entries {
        title.push_str(&format!("\n  {entry}"));
    }
    title.push_str("\nThese servers can send messages into this conversation.");
    if rich {
        return Ok(select_menu_item_in(
            (&title, None),
            &[("Exit", false), ("Enable for this session", false)],
            true,
            0,
            MenuBindings::Confirmation,
        )?
        .is_some_and(|(index, _)| index == 1));
    }
    eprint!("{title}\nType enable to continue, or Enter to exit: ");
    io::stderr().flush()?;
    let mut answer = String::new();
    read_terminal_line(&io::stdin(), &mut answer)?;
    Ok(answer.trim() == "enable")
}

pub(crate) fn confirm_workspace(
    cwd: &Path,
    scope: &Path,
    grants: &[String],
    rich: bool,
) -> io::Result<Option<bool>> {
    let mut body = "noa-code can read and edit files here and run configured commands.".to_owned();
    if scope != cwd {
        body.push_str(&format!("\nApproval applies to {scope:?}"));
    }
    if !grants.is_empty() {
        body.push_str("\nProject permissions");
        for grant in grants {
            body.push_str("\n  ");
            body.push_str(grant);
        }
    }
    let title = format!("Workspace {cwd:?}\n{body}");
    let (width, height) = agent_view::dimensions();
    let fits_menu = title.lines().count() + 4 <= usize::from(height)
        && (grants.is_empty()
            || grants
                .iter()
                .all(|grant| grant.width() + 4 <= usize::from(width)));
    if rich && fits_menu {
        return Ok(select_menu_item(
            &format!(
                "Do you trust this workspace?\n{}\n{body}\nEnter selects · Esc exits",
                safe_text(&cwd.to_string_lossy())
            ),
            &[("Exit", false), ("Trust this workspace", false)],
            false,
        )?
        .map(|(index, _)| index == 1));
    }
    {
        let mut output: Box<dyn Write> = if io::stderr().is_terminal() {
            Box::new(io::stderr().lock())
        } else {
            Box::new(io::stdout().lock())
        };
        write!(output, "{title}\nTrust this workspace? [y/N] ")?;
        output.flush()?;
    }
    let mut answer = String::new();
    Ok((read_terminal_line(&io::stdin(), &mut answer)? != 0)
        .then(|| matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")))
}
