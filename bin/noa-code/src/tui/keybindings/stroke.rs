use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Stroke(pub(super) KeyCode, pub(super) KeyModifiers);

impl Stroke {
    pub(super) fn default_scroll(self) -> bool {
        use KeyCode::*;
        use KeyModifiers as Mod;
        matches!(
            self,
            Self(PageUp | PageDown, Mod::NONE)
                | Self(Home | End, Mod::CONTROL)
                | Self(Left | Right | Up | Down | Home | End, Mod::SHIFT)
                | Self(Char('c'), Mod::SUPER)
        ) || self == Self(Char('c'), Mod::CONTROL | Mod::SHIFT)
    }

    pub(super) fn from_event(event: KeyEvent) -> Self {
        let mut modifiers = event.modifiers;
        let code = match event.code {
            KeyCode::Char(ch) if ch.is_uppercase() => {
                modifiers.insert(KeyModifiers::SHIFT);
                KeyCode::Char(ch.to_lowercase().next().unwrap_or(ch))
            }
            KeyCode::BackTab => {
                modifiers.insert(KeyModifiers::SHIFT);
                KeyCode::Tab
            }
            code => code,
        };
        Self::normalize(code, modifiers)
    }

    fn normalize(code: KeyCode, modifiers: KeyModifiers) -> Self {
        let code = match code {
            KeyCode::Char('7') if modifiers == KeyModifiers::CONTROL => KeyCode::Char('_'),
            KeyCode::Char('_') if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT => {
                KeyCode::Char('-')
            }
            code => code,
        };
        Self(code, modifiers)
    }

    pub(super) fn parse(text: &str) -> Option<Self> {
        if text.split_whitespace().count() != 1 {
            return None;
        }
        let text = text.trim();
        let mut letters = text.chars();
        let shifted = letters.next().is_some_and(char::is_uppercase) && letters.next().is_none();
        let text = text.to_lowercase();
        let (modifiers, key) = if text == "+" {
            ("", "+")
        } else if let Some(modifiers) = text.strip_suffix("++") {
            (modifiers, "+")
        } else {
            text.rsplit_once('+').unwrap_or(("", &text))
        };
        let mut flags = if shifted {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        };
        for modifier in modifiers.split_terminator('+') {
            flags.insert(match modifier {
                "ctrl" | "control" => KeyModifiers::CONTROL,
                "shift" => KeyModifiers::SHIFT,
                "alt" | "opt" | "option" | "meta" => KeyModifiers::ALT,
                "cmd" | "command" | "super" | "win" => KeyModifiers::SUPER,
                _ => return None,
            });
        }
        let code = match key {
            "escape" | "esc" => KeyCode::Esc,
            "enter" | "return" => KeyCode::Enter,
            "tab" => KeyCode::Tab,
            "space" => KeyCode::Char(' '),
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "pageup" => KeyCode::PageUp,
            "pagedown" => KeyCode::PageDown,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "backspace" => KeyCode::Backspace,
            "delete" => KeyCode::Delete,
            "insert" => KeyCode::Insert,
            "+" => KeyCode::Char('+'),
            key if key.chars().count() == 1 => KeyCode::Char(key.chars().next()?),
            function => KeyCode::F(function.strip_prefix('f')?.parse().ok()?),
        };
        if flags == KeyModifiers::CONTROL
            && matches!(code, KeyCode::Char('c' | 'd' | 'm' | '[' | 'i' | 'h'))
        {
            return None;
        }
        Some(Self::normalize(code, flags))
    }

    pub(super) fn label(self) -> String {
        let Self(code, modifiers) = self;
        let mut label = String::new();
        for (modifier, prefix) in [
            (KeyModifiers::CONTROL, "Ctrl+"),
            (KeyModifiers::ALT, "Alt+"),
            (KeyModifiers::SHIFT, "Shift+"),
            (KeyModifiers::SUPER, "Super+"),
        ] {
            if modifiers.contains(modifier) {
                label.push_str(prefix);
            }
        }
        match code {
            KeyCode::Enter => label.push_str("Enter"),
            KeyCode::Up => label.push('↑'),
            KeyCode::Down => label.push('↓'),
            KeyCode::Left => label.push('←'),
            KeyCode::Right => label.push('→'),
            KeyCode::Char(ch) if ch.is_ascii_alphabetic() => label.push(ch.to_ascii_uppercase()),
            KeyCode::Char(' ') => label.push_str("Space"),
            _ => label.push_str(&code.to_string()),
        }
        label
    }
}

pub(super) fn sequence_label(sequence: &[Stroke]) -> String {
    sequence
        .iter()
        .map(|key| key.label())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn parse_sequence(name: &str) -> Option<Vec<Stroke>> {
    name.split_whitespace()
        .map(Stroke::parse)
        .collect::<Option<Vec<_>>>()
        .filter(|sequence| !sequence.is_empty())
}

pub(super) fn extends(sequence: &[Stroke], strokes: &[Stroke]) -> bool {
    sequence.len() > strokes.len() && sequence.starts_with(strokes)
}
