use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::stroke::{Stroke, extends, sequence_label};
use super::{
    AutocompleteKey, AutocompleteScope, ChatKey, KeyContext, Keybindings, SelectKey, Shortcut,
    TranscriptKey,
};

impl Keybindings {
    pub(in crate::tui) fn agent_action(&self, event: KeyEvent) -> Option<Shortcut> {
        let stroke = Stroke::from_event(event);
        self.agents
            .get(&stroke)
            .copied()
            .or_else(|| self.chat.get(&[stroke][..]).and_then(agent_chat_shortcut))
    }

    pub(super) fn match_chat(&self, strokes: &[Stroke]) -> ChatKey {
        if self.chat.keys().any(|sequence| extends(sequence, strokes)) {
            ChatKey::Waiting
        } else {
            self.chat.get(strokes).cloned().unwrap_or(ChatKey::Pass)
        }
    }

    pub(super) fn match_completion(
        &self,
        strokes: &[Stroke],
        scope: AutocompleteScope,
    ) -> Option<ChatKey> {
        let inline_tab = [Stroke(KeyCode::Tab, KeyModifiers::NONE)];
        match_shortcuts(
            &self.autocomplete,
            strokes,
            |action| {
                matches!(scope, AutocompleteScope::Menu)
                    || action == AutocompleteKey::Accept
                    || action == AutocompleteKey::Unbound && strokes == inline_tab
            },
            ChatKey::Autocomplete,
        )
    }

    pub(in crate::tui) fn completion_handles_escape(
        &self,
        key: KeyEvent,
        scope: Option<AutocompleteScope>,
    ) -> bool {
        key.code == KeyCode::Esc
            && key.modifiers.is_empty()
            && scope.is_some_and(|scope| {
                self.match_completion(&[Stroke::from_event(key)], scope)
                    .is_some_and(|binding| {
                        binding != ChatKey::Autocomplete(AutocompleteKey::Unbound)
                    })
            })
    }

    pub(in crate::tui) fn completion_hint(
        &self,
        action: AutocompleteKey,
        default: KeyCode,
    ) -> Option<String> {
        self.action_hint(
            self.autocomplete.keys(),
            KeyContext::Autocomplete,
            ChatKey::Autocomplete(action),
            default,
        )
    }

    pub(super) fn action_hint<'a>(
        &self,
        sequences: impl Iterator<Item = &'a Vec<Stroke>>,
        context: KeyContext,
        action: ChatKey,
        default: KeyCode,
    ) -> Option<String> {
        let default = [Stroke(default, KeyModifiers::NONE)];
        if self.match_context(&default, context) == action {
            return Some(default[0].label());
        }
        sequences
            .filter(|sequence| self.match_context(sequence, context) == action)
            .map(|sequence| sequence_label(sequence))
            .min()
    }

    pub(super) fn match_context(&self, strokes: &[Stroke], context: KeyContext) -> ChatKey {
        if matches!(context, KeyContext::Tabs) {
            return match_shortcuts(&self.tabs, strokes, |_| true, ChatKey::Tab)
                .unwrap_or(ChatKey::Pass);
        }
        if matches!(context, KeyContext::Help) {
            if self
                .help_dismiss
                .iter()
                .any(|sequence| extends(sequence, strokes))
            {
                return ChatKey::Waiting;
            }
            return if strokes == [Stroke(KeyCode::Esc, KeyModifiers::NONE)]
                || self.help_dismiss.contains(strokes)
            {
                ChatKey::DismissHelp
            } else {
                ChatKey::Pass
            };
        }
        if matches!(context, KeyContext::Autocomplete) {
            return self
                .match_completion(strokes, AutocompleteScope::Menu)
                .unwrap_or(ChatKey::Pass);
        }
        if matches!(context, KeyContext::Confirmation { .. }) {
            return match_shortcuts(&self.confirmation, strokes, |_| true, ChatKey::Confirm)
                .unwrap_or(ChatKey::Pass);
        }
        if matches!(context, KeyContext::Settings) {
            return match_shortcuts(&self.settings, strokes, |_| true, ChatKey::Select)
                .unwrap_or(ChatKey::Pass);
        }
        if matches!(
            context,
            KeyContext::Select { .. } | KeyContext::QuestionAnswer
        ) {
            let menu = matches!(context, KeyContext::Select { .. });
            if let Some(action) = match_shortcuts(
                &self.select,
                strokes,
                |action| menu || action == SelectKey::Cancel,
                ChatKey::Select,
            ) {
                return action;
            }
            if menu {
                return ChatKey::Pass;
            }
        }
        let action = match context {
            KeyContext::ExternalEditor | KeyContext::QuestionAnswer => {
                Some(ChatKey::ExternalEditor)
            }
            KeyContext::KillAgents => Some(ChatKey::KillAgents),
            _ => None,
        };
        if let Some(action) = action {
            return if self
                .chat
                .iter()
                .any(|(sequence, binding)| *binding == action && extends(sequence, strokes))
            {
                ChatKey::Waiting
            } else if self.chat.get(strokes) == Some(&action) {
                action
            } else {
                ChatKey::Pass
            };
        }
        if self
            .global_redraw
            .iter()
            .any(|sequence| extends(sequence, strokes))
        {
            return ChatKey::Waiting;
        }
        if self.global_redraw.contains(strokes) {
            return ChatKey::Redraw;
        }
        let redraw =
            if self.chat.iter().any(|(sequence, binding)| {
                *binding == ChatKey::Redraw && extends(sequence, strokes)
            }) {
                ChatKey::Waiting
            } else if self.chat.get(strokes) == Some(&ChatKey::Redraw) {
                ChatKey::Redraw
            } else {
                ChatKey::Pass
            };
        if matches!(context, KeyContext::Redraw) {
            return redraw;
        }
        if matches!(context, KeyContext::HistorySearch) {
            return if self
                .history_search
                .keys()
                .any(|sequence| extends(sequence, strokes))
            {
                ChatKey::Waiting
            } else {
                self.history_search
                    .get(strokes)
                    .copied()
                    .map_or(redraw, ChatKey::History)
            };
        }
        if matches!(
            context,
            KeyContext::Transcript | KeyContext::TranscriptAndScroll
        ) {
            let classic = matches!(context, KeyContext::Transcript);
            let available = |binding: &TranscriptKey| classic || *binding == TranscriptKey::Exit;
            if self
                .transcript
                .iter()
                .any(|(sequence, binding)| available(binding) && extends(sequence, strokes))
            {
                return ChatKey::Waiting;
            }
            if let Some(binding) = self.transcript.get(strokes).filter(|key| available(key)) {
                return ChatKey::Transcript(*binding);
            }
            if classic {
                return redraw;
            }
        }
        if matches!(context, KeyContext::ChatAndDiff) {
            if self.diff_cycle.contains(strokes) {
                return ChatKey::CycleDiffBase;
            }
            if self
                .diff_cycle
                .iter()
                .any(|sequence| extends(sequence, strokes))
            {
                return ChatKey::Waiting;
            }
        }
        let scroll = !matches!(context, KeyContext::Chat);
        let chat = if matches!(context, KeyContext::TranscriptAndScroll) {
            redraw
        } else {
            self.match_chat(strokes)
        };
        if !scroll {
            return chat;
        }
        if chat == ChatKey::Waiting
            || self
                .scroll
                .keys()
                .any(|sequence| extends(sequence, strokes))
        {
            ChatKey::Waiting
        } else {
            self.scroll
                .get(strokes)
                .copied()
                .map_or(chat, ChatKey::Scroll)
        }
    }

    pub(in crate::tui) fn help(&self) -> [String; 2] {
        use Shortcut::*;
        let line = |actions: &[(Shortcut, &str)], fixed: Option<&str>| {
            actions
                .iter()
                .filter_map(|(action, name)| {
                    let active = self
                        .agents
                        .iter()
                        .map(|(key, binding)| (*key, *binding))
                        .chain(self.chat.iter().filter_map(|(sequence, action)| {
                            match sequence.as_slice() {
                                [key] if !self.agents.contains_key(key) => {
                                    agent_chat_shortcut(action).map(|shortcut| (*key, shortcut))
                                }
                                _ => None,
                            }
                        }));
                    active
                        .filter(|&(_, binding)| binding == *action)
                        .map(|(key, _)| key.label())
                        .min()
                        .map(|key| format!("{key} {name}"))
                })
                .chain(fixed.map(str::to_owned))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        [
            line(
                &[
                    (Find, "find"),
                    (SwitchView, "group"),
                    (TogglePin, "pin"),
                    (Rename, "rename"),
                ],
                self.agent_action(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL))
                    .is_none()
                    .then_some("Ctrl+X stop/remove"),
            ),
            line(
                &[
                    (PreviousGroup, "prev"),
                    (NextGroup, "next"),
                    (ExternalEditor, "edit"),
                    (PasteImage, "paste image"),
                ],
                Some("Shift+↑↓ reorder"),
            ),
        ]
    }

    pub(in crate::tui) fn help_dismiss_hint(&self) -> String {
        self.help_dismiss
            .iter()
            .filter(|sequence| {
                self.match_context(sequence, KeyContext::Help) == ChatKey::DismissHelp
            })
            .map(|sequence| sequence_label(sequence))
            .min()
            .unwrap_or_else(|| "Esc".into())
    }
}

fn agent_chat_shortcut(action: &ChatKey) -> Option<Shortcut> {
    match action {
        ChatKey::ExternalEditor => Some(Shortcut::ExternalEditor),
        ChatKey::Undo => Some(Shortcut::Undo),
        ChatKey::PasteImage => Some(Shortcut::PasteImage),
        _ => None,
    }
}

fn match_shortcuts<T: Copy>(
    bindings: &HashMap<Vec<Stroke>, T>,
    strokes: &[Stroke],
    available: impl Fn(T) -> bool,
    action: impl Fn(T) -> ChatKey,
) -> Option<ChatKey> {
    if bindings
        .iter()
        .any(|(sequence, &binding)| extends(sequence, strokes) && available(binding))
    {
        return Some(ChatKey::Waiting);
    }
    bindings
        .get(strokes)
        .copied()
        .filter(|&binding| available(binding))
        .map(action)
}
