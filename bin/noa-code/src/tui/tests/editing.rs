use crate::tui::commands::HELP;
use crate::tui::editor::Editor;
use crate::tui::keybindings;
use crate::tui::prompt::DraftFrame;
use crate::tui::prompt_hints::{prompt_hint, working_hint};
use crate::tui::prompt_keys::{
    Action, PromptMode, chat_edit_event, edit_key, exit_empty_shell, thinking_key,
};
use crate::tui::read_editor::pauses_countdown;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use noa_code_tools::ApprovalCountdown;
use unicode_width::UnicodeWidthStr;

#[test]
fn removal_countdown_pauses_for_typing_while_auto_review_waits_for_an_arrow() {
    let letter = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
    let arrow = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
    let release = KeyEvent::new_with_kind(
        KeyCode::Char('y'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    assert!(pauses_countdown(ApprovalCountdown::CriticalRemoval, letter));
    assert!(!pauses_countdown(ApprovalCountdown::AutoReview, letter));
    assert!(pauses_countdown(ApprovalCountdown::AutoReview, arrow));
    assert!(!pauses_countdown(
        ApprovalCountdown::CriticalRemoval,
        release
    ));
}

#[test]
fn shell_exit_keys_clear_an_empty_shell_draft() {
    for key in [
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
    ] {
        let mut editor = Editor::default();
        editor.insert("!   ");
        assert!(exit_empty_shell(&mut editor, key));
        assert!(editor.text().is_empty());
        editor.insert("! ls");
        assert!(!exit_empty_shell(&mut editor, key));
        assert_eq!(editor.take(), "! ls");
    }
}

#[test]
fn working_hint_keeps_activity_and_time_and_drops_shortcuts_first() {
    let wide = working_hint("Working", "Running read", 75, 100);
    assert_eq!(
        wide,
        "Working · /btw side question · Ctrl+C interrupt · Running read · 1m 15s"
    );
    assert_eq!(
        working_hint("Inspecting fixture", "Running read", 4, 100),
        "Inspecting fixture · /btw side question · Ctrl+C interrupt · Running read · 4s"
    );
    let narrow = working_hint("Working", "Running read, bash", 4, 39);
    assert_eq!(narrow, "Working · Running read, bash · 4s");
    assert!(working_hint("Working", "Waiting for the model", 4, 20).width() <= 20);
    assert!(working_hint("Working", "Waiting for the model", 4, 20).contains("4s"));
}

#[test]
fn thinking_shortcut_recognizes_alt_t_and_the_macos_option_character() {
    let key = |code, modifiers| KeyEvent::new(code, modifiers);
    assert!(thinking_key(key(KeyCode::Char('t'), KeyModifiers::ALT)));
    assert!(!thinking_key(key(KeyCode::Char('t'), KeyModifiers::NONE)));
    assert!(!thinking_key(key(
        KeyCode::Char('t'),
        KeyModifiers::CONTROL
    )));
    assert_eq!(
        thinking_key(key(KeyCode::Char('†'), KeyModifiers::NONE)),
        cfg!(target_os = "macos"),
    );
    assert!(!thinking_key(KeyEvent::new_with_kind(
        KeyCode::Char('t'),
        KeyModifiers::ALT,
        KeyEventKind::Repeat,
    )));
}

#[test]
fn prompt_hints_keep_send_and_help_visible_at_supported_widths() {
    for columns in [20, 32, 40, 43, 44, 60, 80] {
        let width = columns - 1;
        let hint = prompt_hint(PromptMode::Task, width);
        assert!(hint.width() <= width);
        assert!(hint.contains("Enter send"));
        assert!(hint.contains("/help"), "missing help at {columns} columns");
    }
    assert_eq!(prompt_hint(PromptMode::Task, 79), HELP);
}

#[test]
fn dialog_hints_keep_reply_and_interrupt_controls() {
    for width in [43, 59, 79] {
        assert_eq!(
            prompt_hint(PromptMode::Reply, width),
            "Enter reply  ·  Ctrl+C interrupt"
        );
    }
}

#[test]
fn draft_wraps_wide_characters_and_keeps_the_cursor_visible() {
    let mut editor = Editor::default();
    editor.insert("甲乙a\n後");
    let frame = DraftFrame::new(&editor, &editor.layout(4), 2);
    assert_eq!(frame.lines, ["a", "後"]);
    assert_eq!((frame.cursor_row, frame.cursor_column), (1, 2));
    editor.home();
    assert!(editor.vertical(true, &editor.layout(4)));
    assert!(editor.vertical(true, &editor.layout(4)));
    let frame = DraftFrame::new(&editor, &editor.layout(4), 2);
    assert_eq!(frame.lines, ["甲乙", "a"]);
    assert_eq!((frame.cursor_row, frame.cursor_column), (0, 0));
}

#[test]
fn arrows_edit_wrapped_rows_before_recalling_history() {
    let mut editor = Editor::new(vec!["prior task".into()]);
    let arrow = |editor: &mut Editor, code| {
        let layout = editor.layout(4);
        edit_key(editor, KeyEvent::new(code, KeyModifiers::NONE), &layout);
    };
    editor.insert("AB甲CD乙E");
    arrow(&mut editor, KeyCode::Up);
    editor.insert("!");
    assert_eq!(editor.text().iter().collect::<String>(), "AB甲C!D乙E");
    arrow(&mut editor, KeyCode::Up);
    arrow(&mut editor, KeyCode::Up);
    assert_eq!(editor.text().iter().collect::<String>(), "prior task");
    arrow(&mut editor, KeyCode::Down);
    assert_eq!(editor.take(), "AB甲C!D乙E");
}

#[test]
fn modified_enter_edits_and_regular_enter_submits() {
    let mut editor = Editor::default();
    editor.insert("first");
    let key = |modifiers| KeyEvent::new(KeyCode::Enter, modifiers);
    let layout = editor.layout(40);
    assert!(matches!(
        edit_key(&mut editor, key(KeyModifiers::ALT), &layout),
        Action::Continue
    ));
    editor.insert("second");
    let layout = editor.layout(40);
    assert!(matches!(
        edit_key(&mut editor, key(KeyModifiers::NONE), &layout),
        Action::Submit
    ));
    assert_eq!(editor.take(), "first\nsecond");
}

#[test]
fn backslash_enter_replaces_one_backslash_at_the_cursor_with_a_newline() {
    for (input, modifiers, expected) in [
        ("first\\second", KeyModifiers::NONE, "first\nsecond"),
        ("first\\\\second", KeyModifiers::ALT, "first\\\nsecond"),
        ("first\\second", KeyModifiers::SHIFT, "first\nsecond"),
    ] {
        let mut editor = Editor::default();
        editor.insert_paste(input);
        for _ in "second".chars() {
            editor.left();
        }
        let layout = editor.layout(40);
        assert!(matches!(
            edit_key(
                &mut editor,
                KeyEvent::new(KeyCode::Enter, modifiers),
                &layout
            ),
            Action::Continue
        ));
        editor.insert("中");
        assert_eq!(editor.take(), expected.replace('\n', "\n中"));
    }
}

#[test]
fn bound_newline_preserves_backslash_and_unbound_enter_only_continues() {
    use keybindings::ChatKey;

    let mut editor = Editor::default();
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    editor.insert("first\\");
    let key = chat_edit_event(&mut editor, enter, ChatKey::Newline);
    let layout = editor.layout(40);
    assert!(matches!(
        edit_key(&mut editor, key, &layout),
        Action::Continue
    ));
    editor.insert("second");
    let key = chat_edit_event(&mut editor, enter, ChatKey::Unbound);
    assert!(matches!(
        edit_key(&mut editor, key, &layout),
        Action::Continue
    ));
    editor.insert("\\");
    let key = chat_edit_event(&mut editor, enter, ChatKey::Unbound);
    assert!(matches!(
        edit_key(&mut editor, key, &layout),
        Action::Continue
    ));
    assert_eq!(editor.take(), "first\\\nsecond\n");
}
