use std::collections::BTreeMap;
use std::ops::Range;

use noa_code_tools::{AgentDefinition, AgentSource};

use crate::agent_profiles::{self, Definitions};
use crate::tui::Editor;
use crate::tui::keybindings::AutocompleteKey;

use super::targets::Directories;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Agent,
    Directory,
    Command,
    Skill,
}

impl Kind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent",
            Self::Directory => "Directory",
            Self::Command => "Command",
            Self::Skill => "Skill",
        }
    }
}

pub(super) type Inventory = BTreeMap<String, Kind>;

pub(super) fn command_inventory(can_resume: bool) -> Inventory {
    let resume = ["resume", "continue"].into_iter().filter(|_| can_resume);
    crate::tui::SDK_BUILTIN_COMMANDS
        .iter()
        .copied()
        .chain(["exit", "quit", "color"])
        .chain(resume)
        .map(|command| (command.to_owned(), Kind::Command))
        .collect()
}

pub(super) fn agents(
    definitions: &Definitions,
) -> impl Iterator<Item = (&String, &AgentDefinition)> {
    definitions.iter().filter(|(name, definition)| {
        definition.source != AgentSource::Builtin && !name.chars().any(char::is_control)
    })
}

pub(super) fn inventory(definitions: &Definitions, directories: Directories) -> Inventory {
    let mut names = directories
        .into_iter()
        .filter_map(|(name, paths)| {
            (paths.len() == 1 && !name.chars().any(|ch| ch.is_whitespace() || ch.is_control()))
                .then_some((name, Kind::Directory))
        })
        .collect::<Inventory>();
    names.extend(agents(definitions).map(|(name, _)| (name.clone(), Kind::Agent)));
    names
}

#[derive(PartialEq, Eq)]
pub(super) struct Query {
    range: Range<usize>,
    term: String,
    pub(super) kind: QueryKind,
    vim_draft: Option<Vec<char>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueryKind {
    Mention,
    Command,
}

impl QueryKind {
    pub(super) fn prefix(self) -> char {
        match self {
            Self::Mention => '@',
            Self::Command => '/',
        }
    }
}

impl Query {
    pub(super) fn at(editor: &Editor) -> Option<Self> {
        let text = editor.text();
        let cursor = editor.cursor();
        let prefix = &text[..cursor];
        let word_start = prefix
            .iter()
            .rposition(|ch| ch.is_whitespace())
            .map_or(0, |at| at + 1);
        let word: String = prefix[word_start..].iter().collect();
        let (term, kind) = if let Some(command) = word.strip_prefix('/')
            && prefix[..word_start].iter().all(|ch| ch.is_whitespace())
        {
            (command, QueryKind::Command)
        } else {
            (agent_profiles::dispatch_mention(&word)?, QueryKind::Mention)
        };
        let start = cursor - term.chars().count();
        let tail = &text[cursor..];
        let end = cursor + tail.iter().take_while(|ch| !ch.is_whitespace()).count();
        let end = if kind == QueryKind::Mention {
            let name: String = text[start..end].iter().collect();
            let len = agent_profiles::mention_names(&name)
                .last()
                .expect("typed name")
                .chars()
                .count();
            (start + len).max(cursor)
        } else {
            end
        };
        Some(Self {
            range: start..end,
            term: term.to_owned(),
            kind,
            vim_draft: editor.vim_mode().map(|_| text.to_vec()),
        })
    }
}

pub(super) struct Suggestions {
    pub(super) query: Query,
    choices: Vec<(String, Kind)>,
    selected: usize,
    dismissed: bool,
}

impl Suggestions {
    pub(super) fn new(query: Query, inventory: &Inventory) -> Self {
        let term = query.term.to_lowercase();
        let mut choices = inventory
            .iter()
            .filter(|(name, _)| name.to_lowercase().starts_with(&term))
            .map(|(name, kind)| (name.clone(), *kind))
            .collect::<Vec<_>>();
        choices.sort_by_key(|(name, _)| name.to_lowercase() != term);
        Self {
            query,
            choices,
            selected: 0,
            dismissed: false,
        }
    }

    pub(super) fn height(&self, terminal_height: u16) -> u16 {
        if self.dismissed {
            return 0;
        }
        (self.choices.len().min(5) as u16).min(terminal_height.saturating_sub(6))
    }

    pub(super) fn active(&self) -> bool {
        !self.dismissed && !self.choices.is_empty()
    }

    pub(super) fn remains_visible_in_vim(&self, editor: &Editor) -> bool {
        !editor.vim_typing()
            && self.active()
            && self.query.vim_draft.as_deref() == Some(editor.text())
    }

    pub(super) fn visible(&self, count: u16) -> impl Iterator<Item = (&str, Kind, bool)> {
        let count = usize::from(count);
        let start = (self.selected + 1).saturating_sub(count);
        self.choices
            .iter()
            .enumerate()
            .skip(start)
            .take(count)
            .map(|(index, (name, kind))| (name.as_str(), *kind, index == self.selected))
    }

    pub(super) fn complete(&mut self, action: AutocompleteKey, editor: &mut Editor) {
        match action {
            AutocompleteKey::Previous => {
                self.selected = self
                    .selected
                    .checked_sub(1)
                    .unwrap_or(self.choices.len() - 1)
            }
            AutocompleteKey::Next => self.selected = (self.selected + 1) % self.choices.len(),
            AutocompleteKey::Dismiss => self.dismissed = true,
            AutocompleteKey::Accept => {
                let mut name = self.choices[self.selected].0.clone();
                if self.query.range.end == editor.text().len() {
                    name.push(' ');
                }
                editor.replace_range(self.query.range.clone(), &name);
                if let Some(query) = Query::at(editor) {
                    self.query = query;
                }
                self.dismissed = true;
            }
            AutocompleteKey::Unbound => {}
        }
    }
}
