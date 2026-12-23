use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::time::Duration;

use serde_json::json;

use crate::settings;

mod actions;
mod chat_input;
mod config;
mod defaults;
mod matching;
mod stroke;
#[cfg(test)]
mod tests;

pub(super) use actions::{
    AutocompleteKey, AutocompleteScope, ChatKey, ConfirmKey, HistoryKey, KeyContext, ScrollKey,
    SelectKey, Shortcut, TabKey, TranscriptKey,
};
pub(super) use chat_input::ChatChord;
pub(crate) use chat_input::ChatInput;
use config::Revision;
use stroke::Stroke;

pub(crate) const HEADLESS: &str = "/keybindings isn't available in this environment.";
const FILE: &str = "keybindings.json";
const CHORD_TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const WAITING_FOR_KEY: &str = "Waiting for the next key · Esc cancel";
pub(super) const SEQUENCE_TIMED_OUT: &str = "Key sequence timed out.";

pub(crate) fn command(input: &str) -> bool {
    input.trim() == "/keybindings"
}

pub(crate) fn open_config() {
    if let Err(error) = edit_config() {
        eprintln!("Cannot open {FILE}: {error}");
    }
}

fn edit_config() -> io::Result<()> {
    let config = crate::claude_config_dir()
        .ok_or_else(|| io::Error::other("Set CLAUDE_CONFIG_DIR to locate your settings."))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&config)?;
    let directory = config.canonicalize()?;
    let path = directory.join(FILE);
    if settings::read_personal_file(&path, &directory)?.is_none() {
        let starter = json!({
            "$schema": "https://www.schemastore.org/claude-code-keybindings.json",
            "$docs": "https://code.claude.com/docs/en/keybindings",
            "bindings": []
        });
        match crate::sessions::write_private(&path, &format!("{starter:#}\n")) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if settings::read_personal_file(&path, &directory)?.is_none() {
                    return Err(error);
                }
            }
            Err(error) => return Err(error),
        }
    }
    let location = if super::command_output::is_capturing() {
        super::text::home_location(&path)
    } else {
        super::safe_text(&path.to_string_lossy())
    };
    match super::open_in_editor(&path, true, "noa-code-keybindings")? {
        Some(status) if status.success() => println!("Keyboard shortcuts: {location}"),
        Some(_) => {
            return Err(io::Error::other(
                "The keyboard shortcuts editor did not complete successfully.",
            ));
        }
        None => println!("Keyboard shortcuts: {location}\nSet VISUAL or EDITOR to open the file."),
    }
    Ok(())
}

pub(super) struct Keybindings {
    revision: Option<Revision>,
    agents: HashMap<Stroke, Shortcut>,
    chat: HashMap<Vec<Stroke>, ChatKey>,
    global_redraw: HashSet<Vec<Stroke>>,
    diff_cycle: HashSet<Vec<Stroke>>,
    history_search: HashMap<Vec<Stroke>, HistoryKey>,
    help_dismiss: HashSet<Vec<Stroke>>,
    tabs: HashMap<Vec<Stroke>, TabKey>,
    transcript: HashMap<Vec<Stroke>, TranscriptKey>,
    select: HashMap<Vec<Stroke>, SelectKey>,
    autocomplete: HashMap<Vec<Stroke>, AutocompleteKey>,
    confirmation: HashMap<Vec<Stroke>, ConfirmKey>,
    settings: HashMap<Vec<Stroke>, SelectKey>,
    scroll: HashMap<Vec<Stroke>, ScrollKey>,
    wheel: [Option<ScrollKey>; 2],
}
