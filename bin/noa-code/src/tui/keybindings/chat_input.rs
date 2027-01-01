use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};

use super::stroke::{Stroke, sequence_label};
use super::{
    AutocompleteKey, AutocompleteScope, CHORD_TIMEOUT, ChatKey, ConfirmKey, HistoryKey, KeyContext,
    Keybindings, ScrollKey, SelectKey, TabKey, TranscriptKey,
};

pub(crate) struct ChatInput {
    pub(super) config: Option<PathBuf>,
    pub(super) bindings: Keybindings,
    pub(in crate::tui) chord: ChatChord,
}

impl Default for ChatInput {
    fn default() -> Self {
        Self::with_config(crate::claude_config_dir())
    }
}

impl ChatInput {
    pub(in crate::tui) fn with_config(config: Option<PathBuf>) -> Self {
        Self {
            config,
            bindings: Keybindings::default(),
            chord: ChatChord::default(),
        }
    }

    pub(crate) fn refresh_prompt_bindings(&mut self) -> bool {
        if let Some(notice) = self.refresh_notice() {
            eprintln!("{}", crate::tui::safe_text(&notice));
        }
        self.has_edit_bindings()
            || self
                .bindings
                .chat
                .values()
                .any(|binding| matches!(binding, ChatKey::Command(_)))
    }

    fn has_edit_bindings(&self) -> bool {
        self.bindings.chat.values().any(|binding| {
            matches!(
                binding,
                ChatKey::Submit | ChatKey::Newline | ChatKey::Unbound
            )
        })
    }

    pub(in crate::tui) fn edit_hint(&self) -> Option<String> {
        if !self.has_edit_bindings() {
            return None;
        }
        let send = self
            .edit_key_hint(
                ChatKey::Submit,
                &[Stroke(KeyCode::Enter, KeyModifiers::NONE)],
            )
            .map(|label| format!("{label} send"));
        let newline = self
            .edit_key_hint(
                ChatKey::Newline,
                &[
                    Stroke(KeyCode::Char('j'), KeyModifiers::CONTROL),
                    Stroke(KeyCode::Enter, KeyModifiers::ALT),
                    Stroke(KeyCode::Enter, KeyModifiers::SHIFT),
                ],
            )
            .map(|label| format!("{label} newline"));
        let hint = [send, newline]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        Some(hint)
    }

    fn edit_key_hint(&self, action: ChatKey, defaults: &[Stroke]) -> Option<String> {
        self.chat_hint(action).or_else(|| {
            defaults
                .iter()
                .find(|stroke| self.bindings.match_chat(&[**stroke]) == ChatKey::Pass)
                .map(|stroke| stroke.label())
        })
    }

    pub(in crate::tui) fn chat_hint(&self, action: ChatKey) -> Option<String> {
        self.bindings
            .chat
            .iter()
            .filter(|(sequence, binding)| {
                **binding == action && self.bindings.match_chat(sequence) == action
            })
            .map(|(sequence, _)| sequence_label(sequence))
            .min()
    }

    pub(in crate::tui) fn help_dismiss_hint(&self) -> String {
        self.bindings.help_dismiss_hint()
    }

    pub(in crate::tui) fn history_hint(
        &self,
        action: HistoryKey,
        default: KeyCode,
    ) -> Option<String> {
        self.bindings.action_hint(
            self.bindings.history_search.keys(),
            KeyContext::HistorySearch,
            ChatKey::History(action),
            default,
        )
    }

    pub(in crate::tui) fn scroll_bottom_hint(&self) -> Option<String> {
        let action = ChatKey::Scroll(ScrollKey::Bottom);
        let default = Stroke(KeyCode::End, KeyModifiers::CONTROL);
        if self
            .bindings
            .match_context(&[default], KeyContext::ChatAndScroll)
            == ChatKey::Pass
        {
            return Some(default.label());
        }
        self.bindings
            .scroll
            .keys()
            .filter(|sequence| {
                self.bindings
                    .match_context(sequence, KeyContext::ChatAndScroll)
                    == action
            })
            .map(|sequence| sequence_label(sequence))
            .min()
    }

    pub(in crate::tui) fn tab_hint(&self, action: TabKey) -> Option<String> {
        let default = match action {
            TabKey::Previous => KeyCode::Left,
            TabKey::Next => KeyCode::Right,
        };
        self.bindings.action_hint(
            self.bindings.tabs.keys(),
            KeyContext::Tabs,
            ChatKey::Tab(action),
            default,
        )
    }

    pub(in crate::tui) fn try_accept_in(
        &mut self,
        key: KeyEvent,
        context: KeyContext,
    ) -> (ChatKey, Option<String>) {
        let notice = self.refresh_notice();
        let mut chord = self.chord.clone();
        let action = chord.accept(&self.bindings, key, Instant::now(), context);
        if action != ChatKey::Pass {
            self.chord = chord;
        }
        (action, notice)
    }

    pub(in crate::tui) fn refresh_notice(&mut self) -> Option<String> {
        self.bindings
            .refresh(self.config.as_deref())
            .err()
            .map(|error| format!("Cannot load keybindings.json: {error}"))
    }

    pub(in crate::tui) fn accept(&mut self, key: KeyEvent) -> (ChatKey, Option<String>) {
        self.accept_in(key, KeyContext::Chat)
    }

    pub(in crate::tui) fn transcript_hint(&self, action: TranscriptKey) -> Option<String> {
        let mut keys: Vec<_> = self
            .bindings
            .transcript
            .iter()
            .filter(|(_, binding)| **binding == action)
            .map(|(sequence, _)| sequence_label(sequence))
            .collect();
        keys.sort();
        (!keys.is_empty()).then(|| keys.join(" / "))
    }

    pub(in crate::tui) fn select_hint(
        &self,
        action: SelectKey,
        default: KeyCode,
    ) -> Option<String> {
        self.bindings.action_hint(
            self.bindings.select.keys(),
            KeyContext::Select { text_field: false },
            ChatKey::Select(action),
            default,
        )
    }

    pub(in crate::tui) fn confirm_hint(
        &self,
        action: ConfirmKey,
        default: KeyCode,
    ) -> Option<String> {
        self.bindings.action_hint(
            self.bindings.confirmation.keys(),
            KeyContext::Confirmation { text_field: false },
            ChatKey::Confirm(action),
            default,
        )
    }

    pub(in crate::tui) fn completion_hint(&self) -> Option<String> {
        self.bindings
            .completion_hint(AutocompleteKey::Accept, KeyCode::Tab)
    }

    pub(in crate::tui) fn menu_keys(&self) -> crate::tui::completion::MenuKeys {
        let hint = |action, default| self.bindings.completion_hint(action, default);
        let choose = match (
            hint(AutocompleteKey::Previous, KeyCode::Up),
            hint(AutocompleteKey::Next, KeyCode::Down),
        ) {
            (Some(up), Some(down)) if up.chars().count() == 1 && down.chars().count() == 1 => {
                Some(format!("{up}{down}"))
            }
            (Some(up), Some(down)) => Some(format!("{up}/{down}")),
            (up, down) => up.or(down),
        };
        crate::tui::completion::MenuKeys {
            accept: hint(AutocompleteKey::Accept, KeyCode::Tab),
            choose,
            dismiss: hint(AutocompleteKey::Dismiss, KeyCode::Esc),
        }
    }

    pub(in crate::tui) fn completion_handles_escape(
        &self,
        key: KeyEvent,
        scope: Option<AutocompleteScope>,
    ) -> bool {
        self.bindings.completion_handles_escape(key, scope)
    }

    pub(in crate::tui) fn settings_hint(
        &self,
        action: SelectKey,
        default: KeyCode,
    ) -> Option<String> {
        self.bindings.action_hint(
            self.bindings.settings.keys(),
            KeyContext::Settings,
            ChatKey::Select(action),
            default,
        )
    }

    pub(in crate::tui) fn accept_in(
        &mut self,
        key: KeyEvent,
        context: KeyContext,
    ) -> (ChatKey, Option<String>) {
        self.accept_with_completion(key, context, None)
    }

    pub(in crate::tui) fn accept_with_completion(
        &mut self,
        key: KeyEvent,
        context: KeyContext,
        completion: Option<AutocompleteScope>,
    ) -> (ChatKey, Option<String>) {
        let notice = self.refresh_notice();
        (
            self.chord.accept_with_completion(
                &self.bindings,
                key,
                Instant::now(),
                context,
                completion,
            ),
            notice,
        )
    }

    pub(in crate::tui) fn scroll_wheel(&mut self, event: MouseEvent) -> Option<ScrollKey> {
        let direction = match event.kind {
            MouseEventKind::ScrollUp => 0,
            MouseEventKind::ScrollDown => 1,
            _ => return None,
        };
        if !event.modifiers.is_empty() {
            return None;
        }
        let _ = self.refresh_notice();
        self.bindings.wheel[direction]
    }
}

#[derive(Clone, Default)]
pub(in crate::tui) struct ChatChord {
    pub(super) strokes: Vec<Stroke>,
    pub deadline: Option<Instant>,
}

impl ChatChord {
    pub(in crate::tui) fn cancel(&mut self) {
        self.strokes.clear();
        self.deadline = None;
    }

    pub(in crate::tui) fn expire(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.cancel();
            return true;
        }
        false
    }

    pub(in crate::tui) fn accept(
        &mut self,
        bindings: &Keybindings,
        event: KeyEvent,
        now: Instant,
        context: KeyContext,
    ) -> ChatKey {
        self.accept_with_completion(bindings, event, now, context, None)
    }

    pub(super) fn accept_with_completion(
        &mut self,
        bindings: &Keybindings,
        event: KeyEvent,
        now: Instant,
        context: KeyContext,
        completion: Option<AutocompleteScope>,
    ) -> ChatKey {
        self.expire(now);
        let field_text = matches!(
            context,
            KeyContext::ExternalEditor
                | KeyContext::QuestionAnswer
                | KeyContext::Select { text_field: true }
                | KeyContext::Confirmation { text_field: true }
        ) && matches!(event.code, KeyCode::Char(_))
            && event.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        if field_text && self.deadline.is_none() {
            return ChatKey::Pass;
        }
        if event.code == KeyCode::Esc && self.deadline.is_some() {
            self.cancel();
            return ChatKey::Canceled;
        }
        let stroke = Stroke::from_event(event);
        let action_for = |strokes: &[Stroke]| {
            completion
                .and_then(|scope| bindings.match_completion(strokes, scope))
                .unwrap_or_else(|| bindings.match_context(strokes, context))
        };
        self.strokes.push(stroke);
        let mut action = action_for(&self.strokes);
        if action == ChatKey::Pass && self.strokes.len() > 1 && !field_text {
            self.strokes.clear();
            self.strokes.push(stroke);
            action = action_for(&self.strokes);
        }
        if action == ChatKey::Waiting {
            self.deadline = Some(now + CHORD_TIMEOUT);
        } else {
            self.cancel();
        }
        action
    }
}
