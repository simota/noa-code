use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crossterm::event::{KeyCode, KeyModifiers};
use std::collections::HashSet;

use serde_json::{Map, Value};

use super::stroke::{Stroke, parse_sequence};
use super::{
    AutocompleteKey, ChatKey, ConfirmKey, FILE, HistoryKey, Keybindings, ScrollKey, SelectKey,
    Shortcut, TabKey, TranscriptKey,
};
use crate::settings;

#[derive(PartialEq, Eq)]
pub(super) struct Revision {
    identity: (u64, u64),
    modified: (i64, i64),
    changed: (i64, i64),
    bytes: u64,
}

impl Keybindings {
    pub(in crate::tui) fn refresh(&mut self, directory: Option<&Path>) -> io::Result<()> {
        let Some(directory) = directory else {
            return Ok(());
        };
        let path = directory.join(FILE);
        let info = match path.symlink_metadata() {
            Ok(info) => info,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                if self.revision.is_some() {
                    *self = Self::default();
                }
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let revision = Revision {
            identity: (info.dev(), info.ino()),
            modified: (info.mtime(), info.mtime_nsec()),
            changed: (info.ctime(), info.ctime_nsec()),
            bytes: info.len(),
        };
        if self.revision.as_ref() == Some(&revision) {
            return Ok(());
        }
        self.revision = Some(revision);
        let directory = directory.canonicalize()?;
        let file = settings::read_object(&directory.join(FILE), &directory)?;
        let mut next = Self::default();
        if let Some(blocks) = file.get("bindings") {
            let blocks = blocks
                .as_array()
                .ok_or_else(|| io::Error::other("Expected a bindings array."))?;
            for block in blocks {
                next.apply(block);
            }
        }
        self.agents = next.agents;
        self.chat = next.chat;
        self.global_redraw = next.global_redraw;
        self.diff_cycle = next.diff_cycle;
        self.history_search = next.history_search;
        self.help_dismiss = next.help_dismiss;
        self.tabs = next.tabs;
        self.transcript = next.transcript;
        self.select = next.select;
        self.autocomplete = next.autocomplete;
        self.confirmation = next.confirmation;
        self.settings = next.settings;
        self.scroll = next.scroll;
        self.wheel = next.wheel;
        Ok(())
    }

    pub(super) fn apply(&mut self, block: &Value) {
        let Some(bindings) = block["bindings"].as_object() else {
            return;
        };
        match block["context"].as_str() {
            Some("Global") => apply_action_set(&mut self.global_redraw, "app:redraw", bindings),
            Some("DiffPanel") => {
                apply_action_set(&mut self.diff_cycle, "app:cycleDiffBase", bindings);
            }
            Some("HistorySearch") => {
                for (sequence, value) in sequences(bindings) {
                    if let Some(binding) = HistoryKey::parse(value) {
                        self.history_search.insert(sequence, binding);
                    } else if value.is_null() {
                        self.history_search.remove(&sequence);
                    }
                }
            }
            Some("Transcript") => {
                for (sequence, value) in sequences(bindings) {
                    if let Some(binding) = TranscriptKey::parse(value) {
                        self.transcript.insert(sequence, binding);
                    } else if value.is_null() {
                        self.transcript.remove(&sequence);
                    }
                }
            }
            Some("Tabs") => self.apply_tabs(bindings),
            Some("Help") => {
                for (sequence, value) in sequences(bindings) {
                    if value == "help:dismiss" {
                        self.help_dismiss.insert(sequence);
                    } else if value.is_null() {
                        self.help_dismiss.remove(&sequence);
                    }
                }
            }
            Some("Autocomplete") => self.apply_autocomplete(bindings),
            Some("Select") => {
                self.select
                    .extend(sequences(bindings).filter_map(|(sequence, value)| {
                        Some((sequence, SelectKey::parse(value)?))
                    }));
            }
            Some("Confirmation") => {
                self.confirmation.extend(
                    sequences(bindings).filter_map(|(sequence, value)| {
                        Some((sequence, ConfirmKey::parse(value)?))
                    }),
                );
            }
            Some("Settings") => {
                self.settings
                    .extend(sequences(bindings).filter_map(|(sequence, value)| {
                        let action = match value.as_str() {
                            Some("select:accept") => SelectKey::Accept,
                            Some("confirm:no") => SelectKey::Cancel,
                            _ if value.is_null() => SelectKey::Unbound,
                            _ => return None,
                        };
                        Some((sequence, action))
                    }));
            }
            Some("Scroll") => self.apply_scroll(bindings),
            Some("Chat") => self.apply_chat(bindings),
            Some("Agents") => self.apply_agents(bindings),
            _ => (),
        }
    }

    fn apply_tabs(&mut self, bindings: &Map<String, Value>) {
        for (sequence, value) in sequences(bindings) {
            match value.as_str() {
                Some("tabs:next") => {
                    self.tabs.insert(sequence, TabKey::Next);
                }
                Some("tabs:previous") => {
                    self.tabs.insert(sequence, TabKey::Previous);
                }
                _ if value.is_null() => {
                    self.tabs.remove(&sequence);
                }
                _ => {}
            }
        }
    }

    fn apply_autocomplete(&mut self, bindings: &Map<String, Value>) {
        for (sequence, value) in sequences(bindings) {
            if let Some(action) = AutocompleteKey::parse(value) {
                let default = matches!(
                    sequence.as_slice(),
                    [Stroke(
                        KeyCode::Tab | KeyCode::Esc | KeyCode::Up | KeyCode::Down,
                        KeyModifiers::NONE
                    )]
                );
                if action == AutocompleteKey::Unbound && !default {
                    self.autocomplete.remove(&sequence);
                } else {
                    self.autocomplete.insert(sequence, action);
                }
            }
        }
    }

    fn apply_scroll(&mut self, bindings: &Map<String, Value>) {
        for (name, value) in bindings {
            let wheel = match name.to_ascii_lowercase().as_str() {
                "wheelup" => Some(0),
                "wheeldown" => Some(1),
                _ => None,
            };
            if let Some(wheel) = wheel {
                if let Some(binding) = ScrollKey::parse(value)
                    .or_else(|| value.is_null().then_some(ScrollKey::Unbound))
                {
                    self.wheel[wheel] = Some(binding);
                }
                continue;
            }
            let Some(sequence) = parse_sequence(name) else {
                continue;
            };
            if let Some(binding) = ScrollKey::parse(value) {
                self.scroll.insert(sequence, binding);
            } else if value.is_null() {
                if matches!(sequence.as_slice(), [stroke] if stroke.default_scroll()) {
                    self.scroll.insert(sequence, ScrollKey::Unbound);
                } else {
                    self.scroll.remove(&sequence);
                }
            }
        }
    }

    fn apply_chat(&mut self, bindings: &Map<String, Value>) {
        for (sequence, value) in sequences(bindings) {
            match value.as_str() {
                Some("chat:externalEditor") => self.chat.insert(sequence, ChatKey::ExternalEditor),
                Some("chat:stash") => self.chat.insert(sequence, ChatKey::Stash),
                Some("chat:undo") => self.chat.insert(sequence, ChatKey::Undo),
                Some("chat:pasteImage") => self.chat.insert(sequence, ChatKey::PasteImage),
                Some("chat:killAgents") => self.chat.insert(sequence, ChatKey::KillAgents),
                Some("chat:clearInput" | "chat:clearScreen") => {
                    self.chat.insert(sequence, ChatKey::Redraw)
                }
                Some("history:search") => self.chat.insert(sequence, ChatKey::HistorySearch),
                Some("history:previous") => self.chat.insert(sequence, ChatKey::PreviousHistory),
                Some("history:next") => self.chat.insert(sequence, ChatKey::NextHistory),
                Some("chat:submit") => self.chat.insert(sequence, ChatKey::Submit),
                Some("chat:newline") => self.chat.insert(sequence, ChatKey::Newline),
                Some("chat:queueSubmit") => self.chat.insert(sequence, ChatKey::QueueSubmit),
                Some("chat:sendNow") => self.chat.insert(sequence, ChatKey::SendNow),
                _ if value.is_null() && default_edit_key(&sequence) => {
                    self.chat.insert(sequence, ChatKey::Unbound)
                }
                action => match action
                    .and_then(|action| action.strip_prefix("command:"))
                    .filter(|name| {
                        !name.is_empty()
                            && !name.contains('/')
                            && !name.contains(|ch: char| ch.is_whitespace() || ch.is_control())
                    }) {
                    Some(name) => self
                        .chat
                        .insert(sequence, ChatKey::Command(format!("/{name}"))),
                    None => self.chat.remove(&sequence),
                },
            };
        }
    }

    fn apply_agents(&mut self, bindings: &Map<String, Value>) {
        for (name, value) in bindings {
            let Some(stroke) = Stroke::parse(name) else {
                continue;
            };
            let shortcut = match value.as_str() {
                Some("agents:switchView") => Some(Shortcut::SwitchView),
                Some("agents:togglePin") => Some(Shortcut::TogglePin),
                Some("agents:find") => Some(Shortcut::Find),
                Some("agents:rename") => Some(Shortcut::Rename),
                Some("agents:previousGroup") => Some(Shortcut::PreviousGroup),
                Some("agents:nextGroup") => Some(Shortcut::NextGroup),
                _ if value.is_null() => None,
                _ => continue,
            };
            if let Some(shortcut) = shortcut {
                self.agents.insert(stroke, shortcut);
            } else {
                self.agents.remove(&stroke);
            }
        }
    }
}

fn sequences(bindings: &Map<String, Value>) -> impl Iterator<Item = (Vec<Stroke>, &Value)> {
    bindings
        .iter()
        .filter_map(|(name, value)| Some((parse_sequence(name)?, value)))
}

fn apply_action_set(
    shortcuts: &mut HashSet<Vec<Stroke>>,
    action: &str,
    bindings: &Map<String, Value>,
) {
    for (sequence, value) in sequences(bindings) {
        match value.as_str() {
            Some(configured) if configured == action => {
                shortcuts.insert(sequence);
            }
            _ if value.is_null() => {
                shortcuts.remove(&sequence);
            }
            _ => {}
        }
    }
}

fn default_edit_key(sequence: &[Stroke]) -> bool {
    match sequence {
        [Stroke(KeyCode::Enter, modifiers)] => {
            modifiers.is_empty() || modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT)
        }
        [Stroke(KeyCode::Char('j'), modifiers)] => *modifiers == KeyModifiers::CONTROL,
        _ => false,
    }
}
