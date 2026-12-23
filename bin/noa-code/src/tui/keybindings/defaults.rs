use std::collections::{HashMap, HashSet};

use crossterm::event::{KeyCode, KeyModifiers};

use super::stroke::Stroke;
use super::{
    AutocompleteKey, ChatKey, ConfirmKey, HistoryKey, Keybindings, SelectKey, Shortcut, TabKey,
    TranscriptKey,
};

impl Default for Keybindings {
    fn default() -> Self {
        use KeyCode::{Char, Down, End, Enter, Esc, Home, Left, PageDown, PageUp, Right, Tab, Up};
        use KeyModifiers as Mod;
        use Shortcut::*;

        Self {
            revision: None,
            global_redraw: HashSet::new(),
            diff_cycle: HashSet::from([vec![
                Stroke(Char('x'), Mod::CONTROL),
                Stroke(Char('b'), Mod::NONE),
            ]]),
            history_search: HashMap::from([
                (vec![Stroke(Char('r'), Mod::CONTROL)], HistoryKey::Next),
                (vec![Stroke(Esc, Mod::NONE)], HistoryKey::Accept),
                (vec![Stroke(Tab, Mod::NONE)], HistoryKey::Accept),
                (vec![Stroke(Char('c'), Mod::CONTROL)], HistoryKey::Cancel),
                (vec![Stroke(Enter, Mod::NONE)], HistoryKey::Execute),
                (
                    vec![Stroke(Char('s'), Mod::CONTROL)],
                    HistoryKey::CycleScope,
                ),
            ]),
            help_dismiss: HashSet::new(),
            tabs: HashMap::from([
                (vec![Stroke(Tab, Mod::NONE)], TabKey::Next),
                (vec![Stroke(Right, Mod::NONE)], TabKey::Next),
                (vec![Stroke(Tab, Mod::SHIFT)], TabKey::Previous),
                (vec![Stroke(Left, Mod::NONE)], TabKey::Previous),
            ]),
            transcript: HashMap::from([
                (vec![Stroke(Esc, Mod::NONE)], TranscriptKey::Exit),
                (vec![Stroke(Char('q'), Mod::NONE)], TranscriptKey::Exit),
                (vec![Stroke(Char('c'), Mod::CONTROL)], TranscriptKey::Exit),
                (
                    vec![Stroke(Char('e'), Mod::CONTROL)],
                    TranscriptKey::ToggleShowAll,
                ),
            ]),
            select: HashMap::from([
                (vec![Stroke(Down, Mod::NONE)], SelectKey::Next),
                (vec![Stroke(Char('j'), Mod::NONE)], SelectKey::Next),
                (vec![Stroke(Char('n'), Mod::CONTROL)], SelectKey::Next),
                (vec![Stroke(Up, Mod::NONE)], SelectKey::Previous),
                (vec![Stroke(Char('k'), Mod::NONE)], SelectKey::Previous),
                (vec![Stroke(Char('p'), Mod::CONTROL)], SelectKey::Previous),
                (vec![Stroke(PageUp, Mod::NONE)], SelectKey::PageUp),
                (vec![Stroke(PageDown, Mod::NONE)], SelectKey::PageDown),
                (vec![Stroke(Home, Mod::NONE)], SelectKey::First),
                (vec![Stroke(End, Mod::NONE)], SelectKey::Last),
                (vec![Stroke(Enter, Mod::NONE)], SelectKey::Accept),
                (vec![Stroke(Esc, Mod::NONE)], SelectKey::Cancel),
            ]),
            autocomplete: HashMap::from([
                (vec![Stroke(Tab, Mod::NONE)], AutocompleteKey::Accept),
                (vec![Stroke(Esc, Mod::NONE)], AutocompleteKey::Dismiss),
                (vec![Stroke(Up, Mod::NONE)], AutocompleteKey::Previous),
                (vec![Stroke(Down, Mod::NONE)], AutocompleteKey::Next),
            ]),
            confirmation: HashMap::from([
                (vec![Stroke(Enter, Mod::NONE)], ConfirmKey::Yes),
                (vec![Stroke(Esc, Mod::NONE)], ConfirmKey::No),
                (vec![Stroke(Up, Mod::NONE)], ConfirmKey::Previous),
                (vec![Stroke(Down, Mod::NONE)], ConfirmKey::Next),
                (vec![Stroke(Char(' '), Mod::NONE)], ConfirmKey::Toggle),
                (vec![Stroke(Tab, Mod::NONE)], ConfirmKey::NextField),
                (vec![Stroke(Tab, Mod::SHIFT)], ConfirmKey::CycleMode),
            ]),
            settings: HashMap::from([
                (vec![Stroke(Enter, Mod::NONE)], SelectKey::Accept),
                (vec![Stroke(Char(' '), Mod::NONE)], SelectKey::Accept),
                (vec![Stroke(Esc, Mod::NONE)], SelectKey::Cancel),
                (vec![Stroke(Up, Mod::NONE)], SelectKey::Previous),
                (vec![Stroke(Down, Mod::NONE)], SelectKey::Next),
            ]),
            scroll: HashMap::new(),
            wheel: [None; 2],
            agents: HashMap::from([
                (Stroke(Char('s'), Mod::CONTROL), SwitchView),
                (Stroke(Char('t'), Mod::CONTROL), TogglePin),
                (Stroke(Char('f'), Mod::CONTROL), Find),
                (Stroke(Char('r'), Mod::CONTROL), Rename),
                (Stroke(Up, Mod::ALT), PreviousGroup),
                (Stroke(Up, Mod::CONTROL), PreviousGroup),
                (Stroke(Down, Mod::ALT), NextGroup),
                (Stroke(Down, Mod::CONTROL), NextGroup),
            ]),
            chat: HashMap::from([
                (
                    vec![Stroke(Char('g'), Mod::CONTROL)],
                    ChatKey::ExternalEditor,
                ),
                (
                    vec![
                        Stroke(Char('x'), Mod::CONTROL),
                        Stroke(Char('e'), Mod::CONTROL),
                    ],
                    ChatKey::ExternalEditor,
                ),
                (vec![Stroke(Char('s'), Mod::CONTROL)], ChatKey::Stash),
                (vec![Stroke(Char('_'), Mod::CONTROL)], ChatKey::Undo),
                (vec![Stroke(Char('v'), Mod::CONTROL)], ChatKey::PasteImage),
                (vec![Stroke(Char('v'), Mod::ALT)], ChatKey::PasteImage),
                (vec![Stroke(Char('v'), Mod::SUPER)], ChatKey::PasteImage),
                (
                    vec![
                        Stroke(Char('x'), Mod::CONTROL),
                        Stroke(Char('k'), Mod::CONTROL),
                    ],
                    ChatKey::KillAgents,
                ),
                (
                    vec![Stroke(Char('-'), Mod::CONTROL | Mod::SHIFT)],
                    ChatKey::Undo,
                ),
                (vec![Stroke(Char('l'), Mod::CONTROL)], ChatKey::Redraw),
                (vec![Stroke(Char('k'), Mod::SUPER)], ChatKey::Redraw),
                (
                    vec![Stroke(Char('r'), Mod::CONTROL)],
                    ChatKey::HistorySearch,
                ),
                (
                    vec![Stroke(Char('p'), Mod::CONTROL)],
                    ChatKey::PreviousHistory,
                ),
                (vec![Stroke(Char('n'), Mod::CONTROL)], ChatKey::NextHistory),
                (
                    vec![Stroke(Char('x'), Mod::CONTROL), Stroke(Enter, Mod::NONE)],
                    ChatKey::QueueSubmit,
                ),
                (vec![Stroke(Enter, Mod::CONTROL)], ChatKey::SendNow),
                (
                    vec![
                        Stroke(Char('x'), Mod::CONTROL),
                        Stroke(Char('s'), Mod::CONTROL),
                    ],
                    ChatKey::SendNow,
                ),
            ]),
        }
    }
}
