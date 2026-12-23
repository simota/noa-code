use super::{DraftLayout, Editor, QueuedDraft};
use crate::settings::VimPreferences;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::ops::Range;
use std::time::Instant;

mod keys;
mod motion;
mod operator;
mod repeat;
#[cfg(test)]
mod tests;
mod text_object;

#[derive(Default)]
pub(super) struct State {
    mode: Mode,
    remaps: Vec<[char; 2]>,
    insert_prefix: Option<(char, usize, Instant)>,
    pending: Pending,
    count: usize,
    register: Option<(QueuedDraft, bool)>,
    last_find: Option<(char, char)>,
    revision: u64,
    command: ChangeCommand,
    insertion: Option<Insertion>,
    last_change: Option<Change>,
    replay_time: Option<Instant>,
}

#[derive(Default)]
struct ChangeCommand {
    keys: Vec<KeyEvent>,
    count: usize,
    selection: Option<Selection>,
}

#[derive(Clone, Copy)]
enum Selection {
    Characters(usize),
    Lines(usize),
}

struct Insertion {
    length: usize,
    cursor: usize,
    prefix: usize,
    suffix: usize,
    command: ChangeCommand,
    command_changed: bool,
}

struct Change {
    command: ChangeCommand,
    insertion: Option<InsertedText>,
}

struct InsertedText {
    offset: isize,
    removed: usize,
    text: QueuedDraft,
    cursor_from_end: isize,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Mode {
    #[default]
    Disabled,
    Insert,
    Normal,
    Visual {
        anchor: usize,
        lines: bool,
    },
}

#[derive(Default)]
enum Pending {
    #[default]
    None,
    G,
    Operator {
        key: char,
        count: usize,
    },
    OperatorG(char),
    Find {
        key: char,
        count: usize,
        operator: Option<char>,
    },
    Replace(usize),
    Indent {
        direction: char,
        count: usize,
    },
    TextObject {
        around: bool,
        operator: Option<char>,
        count: usize,
    },
}

pub(in crate::tui) enum VimKey {
    Pass(KeyEvent),
    Handled,
    Search,
    Error(&'static str),
}

impl State {
    pub(super) fn clear_draft(&mut self) {
        self.clear_keys();
        self.command = ChangeCommand::default();
        self.insertion = None;
    }

    fn clear_keys(&mut self) {
        self.insert_prefix = None;
        self.pending = Pending::None;
        self.count = 0;
        if matches!(self.mode, Mode::Visual { .. }) {
            self.mode = Mode::Normal;
        }
    }

    pub(super) fn replay_time(&self) -> Option<Instant> {
        self.replay_time
    }

    pub(super) fn forget_insertion(&mut self) {
        self.insertion = None;
    }

    pub(super) fn track_event(&mut self, event: &Event) {
        if matches!(event, Event::Mouse(_) | Event::Paste(_))
            || matches!(event, Event::Key(key) if key.kind != KeyEventKind::Release && printable(*key).is_none())
        {
            self.insert_prefix = None;
        }
    }
}

fn printable(key: KeyEvent) -> Option<char> {
    match (key.code, key.modifiers) {
        (KeyCode::Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) if !ch.is_control() => {
            Some(ch)
        }
        _ => None,
    }
}

impl Editor {
    pub(super) fn vim_track_edit(&mut self, range: &Range<usize>) {
        if self.vim.mode == Mode::Disabled {
            return;
        }
        self.vim_track_insertion(range);
        self.vim.revision = self.vim.revision.wrapping_add(1);
    }

    pub(super) fn vim_track_insertion(&mut self, range: &Range<usize>) {
        if self.vim.mode == Mode::Insert
            && self.vim.insertion.is_none()
            && self.vim.replay_time.is_none()
        {
            self.vim_start_insertion(ChangeCommand::default(), false);
        }
        if let Some(insert) = &mut self.vim.insertion {
            insert.prefix = insert.prefix.min(range.start);
            insert.suffix = insert.suffix.min(self.text.len() - range.end);
        }
    }

    pub(in crate::tui) fn sync_vim(&mut self, preferences: &VimPreferences) {
        match (self.vim.mode, preferences.enabled()) {
            (Mode::Disabled, true) => self.vim.mode = Mode::Insert,
            (Mode::Disabled, false) => return,
            (_, false) => self.vim = State::default(),
            _ => {}
        }
        if self.vim.remaps != preferences.insert_remaps {
            self.vim.remaps.clone_from(&preferences.insert_remaps);
            self.vim.insert_prefix = None;
        }
    }

    pub(in crate::tui) fn vim_mode(&self) -> Option<&'static str> {
        match self.vim.mode {
            Mode::Disabled => None,
            Mode::Insert => Some("INSERT"),
            Mode::Normal => Some("NORMAL"),
            Mode::Visual { lines: false, .. } => Some("VISUAL"),
            Mode::Visual { lines: true, .. } => Some("VISUAL LINE"),
        }
    }

    pub(in crate::tui) fn vim_typing(&self) -> bool {
        matches!(self.vim.mode, Mode::Disabled | Mode::Insert)
    }

    pub(in crate::tui) fn vim_normal(&self) -> bool {
        self.vim.mode == Mode::Normal
    }

    pub(in crate::tui) fn vim_visual_range(&self) -> Option<Range<usize>> {
        let Mode::Visual { anchor, lines } = self.vim.mode else {
            return None;
        };
        let anchor = anchor.min(self.text.len());
        let start = anchor.min(self.cursor);
        let end = anchor.max(self.cursor);
        Some(if lines {
            self.line_start_at(start)..self.line_end_at(end)
        } else {
            self.with_chip_boundaries(start..self.vim_inclusive_end(end))
        })
    }

    pub(in crate::tui) fn vim_key(&mut self, key: KeyEvent, layout: &DraftLayout) -> VimKey {
        self.vim_key_at(key, layout, Instant::now())
    }
}
