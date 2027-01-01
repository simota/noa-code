use std::collections::{HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::style::Color;
use noa_code_agent::Session;

use super::keybindings::{ChatInput, ChatKey, HistoryKey, KeyContext};
use super::{Editor, QueuedDraft, clip_with_ellipsis, safe_text};
use crate::managed_sessions::Store;
use crate::sessions;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Session,
    Project,
    All,
}

impl Scope {
    fn next(self) -> Self {
        match self {
            Self::Session => Self::Project,
            Self::Project => Self::All,
            Self::All => Self::Session,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Session => "This session",
            Self::Project => "This project",
            Self::All => "All projects",
        }
    }
}

pub(super) enum Action {
    Pass,
    Update,
    Redraw,
    Close,
    Submit,
}

pub(super) struct Search {
    fullscreen: bool,
    scope: Scope,
    cwd: PathBuf,
    transcript: Option<PathBuf>,
    current: Vec<QueuedDraft>,
    earlier: Vec<SessionHistory>,
    saved: Option<Vec<SessionHistory>>,
    query: String,
    matches: Vec<(Option<usize>, usize)>,
    selected: usize,
    notice: Option<String>,
    hint: String,
}

#[derive(Clone)]
pub(super) struct SessionHistory {
    pub(super) cwd: PathBuf,
    pub(super) transcript: Option<PathBuf>,
    pub(super) drafts: Vec<QueuedDraft>,
}

pub(super) fn saved_sessions(
    cwd: Option<&Path>,
    transcript: Option<&Path>,
    earlier: &[SessionHistory],
) -> io::Result<Vec<SessionHistory>> {
    let excluded: HashSet<_> = transcript
        .into_iter()
        .chain(
            earlier
                .iter()
                .filter_map(|history| history.transcript.as_deref()),
        )
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    let mut history = Vec::new();
    for path in Store::from_environment()?.paths(false)? {
        if path
            .canonicalize()
            .is_ok_and(|path| excluded.contains(&path))
            || cwd.is_some_and(|cwd| !Session::inspect(&path).is_ok_and(|config| config.cwd == cwd))
        {
            continue;
        }
        let Ok(saved) = Session::read(&path) else {
            continue;
        };
        if cwd.is_some_and(|cwd| saved.config.cwd != cwd) {
            continue;
        }
        let prompts = sessions::editor_history(
            &saved.messages,
            &saved.task_inputs,
            &saved.context.recalled_prompts,
            sessions::HistoryTranscript::Archived(&path),
        )
        .into_iter()
        .rev()
        .collect();
        history.push(SessionHistory {
            cwd: saved.config.cwd,
            transcript: Some(path),
            drafts: prompts,
        });
    }
    Ok(history)
}

fn hint(chat: &ChatInput, fullscreen: bool) -> String {
    use HistoryKey::*;
    let label = |action, default, what: &str| {
        chat.history_hint(action, default)
            .map(|key| format!("{key} {what}"))
    };
    let parts = if fullscreen {
        vec![
            Some("↑/↓ select".to_owned()),
            label(CycleScope, KeyCode::Null, "scope"),
            Some("Enter or Tab recall".to_owned()),
            Some("Esc cancel".to_owned()),
        ]
    } else {
        vec![
            label(Next, KeyCode::Null, "older"),
            label(Execute, KeyCode::Enter, "run"),
            label(Accept, KeyCode::Tab, "edit"),
            label(Cancel, KeyCode::Null, "cancel").or_else(|| Some("Ctrl+C cancel".to_owned())),
        ]
    };
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

impl Search {
    pub(super) fn new(editor: &Editor, cwd: &Path, fullscreen: bool, chat: &ChatInput) -> Self {
        let mut search = Self {
            fullscreen,
            scope: if fullscreen {
                Scope::Session
            } else {
                Scope::All
            },
            cwd: cwd.to_owned(),
            transcript: editor.transcript().map(Path::to_owned),
            current: editor.history().iter().rev().cloned().collect(),
            earlier: editor
                .earlier_history()
                .iter()
                .filter(|history| {
                    editor.transcript().is_none()
                        || history.transcript.as_deref() != editor.transcript()
                })
                .cloned()
                .collect(),
            saved: None,
            query: String::new(),
            matches: Vec::new(),
            selected: 0,
            notice: None,
            hint: hint(chat, fullscreen),
        };
        search.filter();
        search
    }

    fn filter(&mut self) {
        if self.scope != Scope::Session && self.saved.is_none() {
            let saved = match saved_sessions(None, self.transcript.as_deref(), &self.earlier) {
                Ok(saved) => saved,
                Err(error) => {
                    self.notice = Some(format!(
                        "Cannot read saved history · {}",
                        safe_text(&error.to_string())
                    ));
                    Vec::new()
                }
            };
            self.saved = Some(self.earlier.iter().cloned().chain(saved).collect());
        }
        let query = self.query.to_lowercase();
        let mut seen = HashSet::new();
        let saved = self.saved.as_deref().unwrap_or_default();
        let sources = std::iter::once((None, self.current.as_slice())).chain(
            saved.iter().enumerate().filter_map(|(index, history)| {
                (self.scope == Scope::All
                    || self.scope == Scope::Project && history.cwd == self.cwd)
                    .then_some((Some(index), history.drafts.as_slice()))
            }),
        );
        self.matches.clear();
        for (source, drafts) in sources {
            self.matches
                .extend(drafts.iter().enumerate().filter_map(|(index, draft)| {
                    (!draft.text.trim().is_empty()
                        && (query.is_empty() || draft.text.to_lowercase().contains(&query))
                        && (draft.has_recoverable_images() || seen.insert(draft.text.as_str())))
                    .then_some((source, index))
                }));
        }
        self.selected = 0;
    }

    fn draft(&self, (source, index): (Option<usize>, usize)) -> &QueuedDraft {
        match source {
            None => &self.current[index],
            Some(source) => {
                &self.saved.as_ref().expect("saved history loaded")[source].drafts[index]
            }
        }
    }

    fn selected(&self) -> Option<&QueuedDraft> {
        self.matches
            .get(self.selected)
            .map(|&entry| self.draft(entry))
    }

    fn move_selection(&mut self, older: bool) {
        if !self.matches.is_empty() {
            let count = self.matches.len();
            self.selected = if older {
                (self.selected + 1) % count
            } else {
                (self.selected + count - 1) % count
            };
        }
    }

    fn accept(&self, editor: &mut Editor, submit: bool) -> Action {
        if let Some(draft) = self.selected() {
            editor.restore_history(draft);
            if submit {
                return Action::Submit;
            }
        } else if submit {
            return Action::Update;
        }
        Action::Close
    }

    pub(super) fn event(
        &mut self,
        event: &Event,
        editor: &mut Editor,
        chat: &mut ChatInput,
    ) -> Action {
        match event {
            Event::Paste(text) => {
                self.query.push_str(
                    &safe_text(text)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                self.filter();
            }
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                if matches!(
                    (key.code, key.modifiers),
                    (KeyCode::Char('c'), KeyModifiers::CONTROL)
                ) {
                    chat.chord.cancel();
                    return Action::Close;
                }
                let (binding, _) = chat.accept_in(*key, KeyContext::HistorySearch);
                self.hint = hint(chat, self.fullscreen);
                match binding {
                    ChatKey::Redraw => return Action::Redraw,
                    ChatKey::History(HistoryKey::Next) => {
                        self.move_selection(true);
                        return Action::Update;
                    }
                    ChatKey::History(HistoryKey::CycleScope) if self.fullscreen => {
                        self.scope = self.scope.next();
                        self.filter();
                        return Action::Update;
                    }
                    ChatKey::History(HistoryKey::Accept) if !self.fullscreen => {
                        return self.accept(editor, false);
                    }
                    ChatKey::History(HistoryKey::Execute) if !self.fullscreen => {
                        return self.accept(editor, true);
                    }
                    ChatKey::History(HistoryKey::Cancel) if !self.fullscreen => {
                        return Action::Close;
                    }
                    ChatKey::Waiting | ChatKey::Canceled => return Action::Update,
                    _ => {}
                }
                match (key.code, key.modifiers) {
                    (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                        self.query.clear();
                        self.filter();
                    }
                    (KeyCode::Esc, _) if self.fullscreen => return Action::Close,
                    (KeyCode::Enter | KeyCode::Tab, KeyModifiers::NONE) if self.fullscreen => {
                        return self.accept(editor, false);
                    }
                    (KeyCode::Up, KeyModifiers::NONE) if self.fullscreen => {
                        self.move_selection(false)
                    }
                    (KeyCode::Down, KeyModifiers::NONE) if self.fullscreen => {
                        self.move_selection(true)
                    }
                    (KeyCode::Backspace, KeyModifiers::NONE) => {
                        if self.query.pop().is_none() && !self.fullscreen {
                            return Action::Close;
                        }
                        self.filter();
                    }
                    (KeyCode::Char(ch), modifiers)
                        if !ch.is_control()
                            && !modifiers.intersects(
                                KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                            ) =>
                    {
                        self.query.push(ch);
                        self.filter();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        Action::Update
    }

    pub(super) fn preview(&self) -> (Editor, String) {
        let mut input = Editor::default();
        if self.fullscreen {
            input.insert(&self.query);
            let hint = self.notice.as_deref().unwrap_or(&self.hint);
            (input, hint.to_owned())
        } else {
            let (text, hint) = self.scrolling_preview();
            input.insert(text);
            (input, hint)
        }
    }

    pub(super) fn scrolling_preview(&self) -> (&str, String) {
        let text = self.selected().map_or("", |draft| draft.text.as_str());
        let status = self
            .notice
            .as_deref()
            .unwrap_or(if self.matches.is_empty() {
                "No matches"
            } else {
                &self.hint
            });
        (text, format!("History search [{}] · {status}", self.query))
    }

    pub(super) fn rows(&self, width: usize, height: usize) -> VecDeque<(String, Option<Color>)> {
        let mut rows = VecDeque::new();
        rows.push_back((
            format!("Prompt history · {}", self.scope.label()),
            Some(Color::Cyan),
        ));
        let list_height = height.saturating_sub(5).max(1);
        let start = self.selected.saturating_sub(list_height - 1);
        for (index, &entry) in self
            .matches
            .iter()
            .enumerate()
            .skip(start)
            .take(list_height)
        {
            let summary = self
                .draft(entry)
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let active = index == self.selected;
            let marker = if active { "›" } else { " " };
            rows.push_back((
                format!("{marker} {}", safe_text(&summary)),
                active.then_some(Color::Cyan),
            ));
        }
        if let Some(draft) = self.selected() {
            if height.saturating_sub(rows.len()) >= 2 {
                rows.push_back(("Preview".into(), Some(Color::Grey)));
                for line in draft.text.lines().take((height - rows.len()).min(3)) {
                    rows.push_back((safe_text(line), None));
                }
            }
        } else {
            rows.push_back(("No matches".into(), Some(Color::Grey)));
        }
        rows.truncate(height);
        for (line, _) in &mut rows {
            *line = clip_with_ellipsis(line, width);
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_search_query_strips_terminal_control_characters() {
        let mut editor = Editor::default();
        editor.remember("Look up archived output".into());
        let mut search = Search::new(&editor, Path::new("."), true, &ChatInput::default());
        search.event(
            &Event::Paste("archived\x1b\x07 output".into()),
            &mut editor,
            &mut ChatInput::default(),
        );
        assert_eq!(search.query, "archived output");
        assert_eq!(
            search.selected().map(|draft| draft.text.as_str()),
            Some("Look up archived output")
        );
    }

    #[test]
    fn hints_follow_the_keys_bound_in_the_history_search_context() {
        let editor = Editor::default();
        let preview = |chat: &ChatInput, fullscreen| {
            Search::new(&editor, Path::new("."), fullscreen, chat)
                .preview()
                .1
        };
        let defaults = ChatInput::with_config(None);
        assert_eq!(
            preview(&defaults, true),
            "↑/↓ select · Ctrl+S scope · Enter or Tab recall · Esc cancel"
        );
        assert_eq!(
            hint(&defaults, false),
            "Ctrl+R older · Enter run · Tab edit · Ctrl+C cancel"
        );
        let root = noa_code_tools::tempdir().unwrap();
        std::fs::write(
            root.path().join("keybindings.json"),
            r#"{"bindings":[{"context":"HistorySearch","bindings":{
                "ctrl+r":null,"ctrl+x":"historySearch:next","ctrl+s":null}}]}"#,
        )
        .unwrap();
        let mut chat = ChatInput::with_config(Some(root.path().to_owned()));
        assert_eq!(chat.refresh_notice(), None);
        assert!(hint(&chat, false).starts_with("Ctrl+X older"));
        assert!(!preview(&chat, true).contains("scope"));
    }
}
