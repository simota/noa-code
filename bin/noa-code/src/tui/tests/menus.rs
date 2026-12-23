use crate::tui::keybindings;
use crate::tui::menu::{menu_title_lines, park_menu_cursor, show_parked_cursor};
use crate::tui::model_setting::read_model_setting;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthStr;

#[test]
fn model_picker_renders_disabled_rows_and_ignores_selection_keys_on_them() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let path = workspace.path().join("screen");
    let screen = std::fs::File::create(&path).unwrap();
    let picker = crate::model_controls::ModelPicker {
        options: vec![("sonnet".into(), None)],
        unavailable: vec![("Fable 5.2".into(), "Requires data retention.".into())],
        ..Default::default()
    };
    let mut keys = [
        KeyCode::Down,
        KeyCode::Enter,
        KeyCode::Char('s'),
        KeyCode::Down,
        KeyCode::Enter,
    ]
    .into_iter();
    let choice = read_model_setting(
        || screen.try_clone().unwrap(),
        "Model",
        &picker,
        None,
        || {
            Ok(Event::Key(KeyEvent::new(
                keys.next().expect("expected a selectable row"),
                KeyModifiers::NONE,
            )))
        },
        keybindings::ChatInput::with_config(None),
    )
    .unwrap()
    .unwrap();
    assert!(keys.next().is_none());
    assert_eq!(choice.value, "sonnet");
    assert!(choice.save);
    let output = std::fs::read_to_string(path).unwrap();
    assert!(output.contains("Fable 5.2 · Requires data retention."));
}

#[test]
fn accessible_menus_leave_the_terminal_cursor_on_the_highlighted_row() {
    let mut out = Vec::new();
    park_menu_cursor(&mut out, false).unwrap();
    show_parked_cursor(&mut out, false).unwrap();
    assert!(out.is_empty());
    park_menu_cursor(&mut out, true).unwrap();
    out.extend_from_slice(b"Copy on select");
    show_parked_cursor(&mut out, true).unwrap();
    assert_eq!(out, b"\x1b7Copy on select\x1b8\x1b[?25h");
}

#[test]
fn menu_titles_wrap_at_word_boundaries_when_the_rows_fit_and_clip_otherwise() {
    let title = "Do you trust this workspace?\nnoa-code can read and edit files here and run configured commands.";
    let wrapped = menu_title_lines(title, 38, 10);
    assert_eq!(
        wrapped,
        [
            "Do you trust this workspace?",
            "noa-code can read and edit files here",
            "and run configured commands.",
        ]
    );
    let clipped = menu_title_lines(title, 38, 2);
    assert_eq!(clipped.len(), 2);
    assert!(clipped[1].ends_with('…'));
    assert!(clipped.iter().all(|line| line.width() <= 38));
}
