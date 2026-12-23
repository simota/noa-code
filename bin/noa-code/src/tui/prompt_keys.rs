use super::editor::{DraftLayout, Editor, QueuedDraft};
use super::{exit_confirmation, keybindings, terminal_options};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

pub(super) enum EditorInput {
    Draft(QueuedDraft, Option<String>),
    Command(String),
    Agents,
    Thinking,
    TeamPanel,
    ToggleChecklist,
    Transcript,
    Recap(String),
    CyclePermissions,
    Background,
    FileNotice,
    DeadlineElapsed,
    Rewind,
}

pub(super) fn cycle_permission_key(key: KeyEvent) -> bool {
    key.code == KeyCode::BackTab || key.code == KeyCode::Tab && key.modifiers == KeyModifiers::SHIFT
}

pub(super) fn thinking_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && (key.code == KeyCode::Char('t') && key.modifiers == KeyModifiers::ALT
            || cfg!(target_os = "macos")
                && key.code == KeyCode::Char('†')
                && key.modifiers.is_empty())
}

pub(super) fn checklist_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && key.code == KeyCode::Char('t')
        && key.modifiers == KeyModifiers::CONTROL
}

pub(super) fn teammate_panel_key(key: KeyEvent) -> bool {
    key.kind == KeyEventKind::Press
        && key.code == KeyCode::Down
        && key.modifiers == KeyModifiers::ALT
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum PromptMode {
    Task,
    TaskWithoutCommands,
    Reply,
    ContextFull,
    ContextFullWithoutCommands,
    Working,
}

pub(super) fn exit_empty_shell(editor: &mut Editor, key: KeyEvent) -> bool {
    let exit = matches!(
        (key.code, key.modifiers),
        (KeyCode::Esc | KeyCode::Backspace, KeyModifiers::NONE)
            | (KeyCode::Char('u'), KeyModifiers::CONTROL),
    );
    if exit && editor.text()[1..].iter().all(|ch| ch.is_whitespace()) {
        editor.clear();
        return true;
    }
    false
}

pub(super) fn complete_command(editor: &mut Editor, matches: &mut [String]) {
    editor.replace_text(&matches[0]);
    matches.rotate_left(1);
}

pub(super) enum Action {
    Continue,
    Submit,
    Exit,
}

pub(super) fn chat_edit_event(
    editor: &mut Editor,
    key: KeyEvent,
    binding: keybindings::ChatKey,
) -> KeyEvent {
    use keybindings::ChatKey;
    match binding {
        ChatKey::Submit => KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        ChatKey::Newline => KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL),
        ChatKey::PreviousHistory => KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        ChatKey::NextHistory => KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        ChatKey::Undo => {
            editor.undo();
            KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)
        }
        ChatKey::Unbound => {
            if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                editor.newline_on_enter(false);
            }
            KeyEvent::new(KeyCode::Null, KeyModifiers::NONE)
        }
        _ => key,
    }
}

pub(super) fn edit_reply_key(editor: &mut Editor, key: KeyEvent, layout: &DraftLayout) -> Action {
    editor.track_kill_sequence(&Event::Key(key));
    if editor.edit_readline(key).is_some() {
        Action::Continue
    } else {
        edit_key(editor, key, layout)
    }
}

pub(super) fn edit_key(editor: &mut Editor, key: KeyEvent, layout: &DraftLayout) -> Action {
    let modifiers = key.modifiers;
    let control = modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter if modifiers.intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) => {
            editor.newline_on_enter(true);
        }
        KeyCode::Enter if modifiers.is_empty() => {
            if !editor.newline_on_enter(false) {
                return Action::Submit;
            }
        }
        KeyCode::Char('j') if control => editor.insert("\n"),
        KeyCode::Char('c') if control => {
            if editor.text().is_empty() {
                return Action::Exit;
            }
            editor.remember_cleared_draft();
        }
        KeyCode::Char('d') if exit_confirmation::control_d(key) => {
            if editor.text().is_empty() {
                return Action::Exit;
            }
            editor.delete();
        }
        KeyCode::Home | KeyCode::Char('a') if key.code == KeyCode::Home || control => editor.home(),
        KeyCode::End | KeyCode::Char('e') if key.code == KeyCode::End || control => editor.end(),
        KeyCode::Left => editor.left(),
        KeyCode::Right => editor.right(),
        KeyCode::Up if !editor.vertical(true, layout) => {
            editor.recall(true);
        }
        KeyCode::Down if !editor.vertical(false, layout) => {
            editor.recall(false);
        }
        KeyCode::Backspace => editor.backspace(),
        KeyCode::Delete => editor.delete(),
        KeyCode::Tab => editor.insert("\t"),
        KeyCode::Char(ch)
            if !modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) =>
        {
            editor.insert_char(ch);
            if ch == ':' && terminal_options::options().emoji_completion {
                editor.replace_emoji_shortcode();
            }
        }
        _ => {}
    }
    Action::Continue
}
