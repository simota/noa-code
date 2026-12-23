use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crate::sessions;

const TITLE: &str = "Export conversation";
const COPY: &str = "Copy to clipboard";
const SAVE: &str = "Save to a file";
const USAGE: &str = "Use /export <path>";
pub(crate) const EMPTY: &str = "No conversation to export.";

pub(crate) fn command(text: &str) -> Option<&str> {
    let (name, argument) = super::split_command(text);
    (name == "/export").then_some(argument)
}

pub(crate) fn empty_notice(argument: &str) -> &'static str {
    if argument.is_empty() && !io::stdin().is_terminal() {
        USAGE
    } else {
        EMPTY
    }
}

pub(crate) fn run(
    cwd: &Path,
    argument: &str,
    rich: bool,
    text: impl FnOnce() -> String,
) -> io::Result<Option<String>> {
    let stdin = io::stdin();
    let filename = if !argument.is_empty() {
        argument.to_owned()
    } else {
        if !stdin.is_terminal() {
            return Ok(Some(USAGE.into()));
        }
        let rich = rich && super::available() && !super::screen_reader::enabled();
        let choice = if rich {
            super::select_menu_item(TITLE, &[(COPY, false), (SAVE, false)], false)?
                .map(|(index, _)| index)
        } else {
            eprintln!("{TITLE}");
            super::screen_reader::print_menu_entries([COPY, SAVE], None);
            super::screen_reader::numbered_choice(2, None)?.map(|(index, _)| index)
        };
        match choice {
            Some(0) => {
                let stdout = io::stdout();
                let mut out: Box<dyn Write> = if stdout.is_terminal() {
                    Box::new(stdout.lock())
                } else {
                    Box::new(io::stderr().lock())
                };
                let destination = super::copy::send_to_clipboard(&mut out, &text())?;
                out.flush()?;
                return Ok(Some(format!("Transcript sent to {destination}.")));
            }
            Some(1) => {
                eprintln!("Save transcript to a new file (empty cancels).");
                let Some(filename) = crate::terminal_reply(&stdin, rich)? else {
                    return Ok(None);
                };
                let filename = filename.trim();
                if filename.is_empty() {
                    return Ok(None);
                }
                filename.to_owned()
            }
            Some(_) => unreachable!("two export actions"),
            None => return Ok(None),
        }
    };
    let path = cwd.join(filename);
    sessions::write_private(&path, &text())?;
    Ok(Some(format!(
        "Transcript written to {}",
        super::result_location(&path, cwd)
    )))
}
