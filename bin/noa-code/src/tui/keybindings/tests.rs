use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::stroke::parse_sequence;
use super::*;

#[test]
fn enter_binding_labels_match_the_prompt_on_every_platform() {
    assert_eq!(
        Stroke(KeyCode::Enter, KeyModifiers::SHIFT).label(),
        "Shift+Enter"
    );
}

#[test]
fn autocomplete_bindings_override_chat_only_while_completing() {
    use AutocompleteKey::*;
    use KeyCode::*;
    use KeyModifiers as Mod;

    let mut bindings = Keybindings::default();
    bindings.apply(&json!({
        "context": "Autocomplete",
        "bindings": {
            "tab": null, "escape": null, "up": null, "down": null,
            "ctrl+x y": "autocomplete:accept",
            "ctrl+s": "autocomplete:dismiss",
            "ctrl+n": "autocomplete:next",
            "ctrl+t p": "autocomplete:previous",
            "p": "autocomplete:previous"
        }
    }));
    bindings.apply(&json!({
        "context": "Autocomplete",
        "bindings": { "ctrl+t p": null, "space": null }
    }));
    let mut chord = ChatChord::default();
    let mut press = |code, modifiers, completion| {
        chord.accept_with_completion(
            &bindings,
            KeyEvent::new(code, modifiers),
            Instant::now(),
            KeyContext::ChatAndScroll,
            completion,
        )
    };
    let visible = Some(AutocompleteScope::Menu);
    let inline = Some(AutocompleteScope::Inline);
    for code in [Tab, Esc, Up, Down] {
        assert!(press(code, Mod::NONE, visible) == ChatKey::Autocomplete(Unbound));
    }
    assert!(press(Char('s'), Mod::CONTROL, visible) == ChatKey::Autocomplete(Dismiss));
    assert!(press(Char('s'), Mod::CONTROL, inline) == ChatKey::Stash);
    assert!(press(Char('s'), Mod::CONTROL, None) == ChatKey::Stash);
    assert!(press(Char('n'), Mod::CONTROL, visible) == ChatKey::Autocomplete(Next));
    assert!(press(Char('p'), Mod::NONE, visible) == ChatKey::Autocomplete(Previous));
    assert!(press(Char('p'), Mod::NONE, None) == ChatKey::Pass);
    assert!(press(Char(' '), Mod::NONE, visible) == ChatKey::Pass);
    assert!(press(Char('t'), Mod::CONTROL, visible) == ChatKey::Pass);
    assert!(press(Char('x'), Mod::CONTROL, visible) == ChatKey::Waiting);
    assert!(press(Char('y'), Mod::NONE, visible) == ChatKey::Autocomplete(Accept));
    assert!(press(Char('x'), Mod::CONTROL, visible) == ChatKey::Waiting);
    assert!(press(Enter, Mod::NONE, visible) == ChatKey::QueueSubmit);
}

#[test]
fn confirmation_bindings_stay_scoped_and_preserve_printable_field_input() {
    let mut bindings = Keybindings::default();
    bindings.apply(&serde_json::json!({
        "context":"Confirmation",
        "bindings":{
            "y":"confirm:yes",
            "enter":null,
            "escape":null,
            "ctrl+q":"confirm:no",
            "ctrl+x y":"confirm:yes",
            "ctrl+x n":"confirm:no",
            "ctrl+t":"confirm:nextField"
        }
    }));
    bindings.apply(&serde_json::json!({
        "context":"Settings",
        "bindings":{"alt+s":"select:accept", "ctrl+w":"confirm:no"}
    }));
    let menu = KeyContext::Confirmation { text_field: false };
    let field = KeyContext::Confirmation { text_field: true };
    let list = KeyContext::Select { text_field: false };
    let mut chord = ChatChord::default();
    let mut press = |context, key, modifiers| {
        chord.accept(
            &bindings,
            KeyEvent::new(key, modifiers),
            Instant::now(),
            context,
        )
    };
    use KeyModifiers as Mod;
    assert!(matches!(
        press(menu, KeyCode::Enter, Mod::NONE),
        ChatKey::Confirm(ConfirmKey::Unbound)
    ));
    assert!(matches!(
        press(menu, KeyCode::Char('y'), Mod::NONE),
        ChatKey::Confirm(ConfirmKey::Yes)
    ));
    assert!(matches!(
        press(field, KeyCode::Char('y'), Mod::NONE),
        ChatKey::Pass
    ));
    assert!(matches!(
        press(field, KeyCode::Char('x'), Mod::CONTROL),
        ChatKey::Waiting
    ));
    assert!(matches!(
        press(field, KeyCode::Char('y'), Mod::NONE),
        ChatKey::Confirm(ConfirmKey::Yes)
    ));
    assert!(matches!(
        press(list, KeyCode::Enter, Mod::NONE),
        ChatKey::Select(SelectKey::Accept)
    ));
    assert!(matches!(
        press(KeyContext::Settings, KeyCode::Enter, Mod::NONE),
        ChatKey::Select(SelectKey::Accept)
    ));
    assert!(matches!(
        press(KeyContext::Settings, KeyCode::Esc, Mod::NONE),
        ChatKey::Select(SelectKey::Cancel)
    ));
    assert!(matches!(
        press(KeyContext::Settings, KeyCode::Char('q'), Mod::CONTROL),
        ChatKey::Pass
    ));
    assert!(matches!(
        press(KeyContext::Settings, KeyCode::Char('w'), Mod::CONTROL),
        ChatKey::Select(SelectKey::Cancel)
    ));
    assert!(matches!(
        press(KeyContext::Settings, KeyCode::Char('s'), Mod::ALT),
        ChatKey::Select(SelectKey::Accept)
    ));
    assert!(matches!(
        press(KeyContext::Settings, KeyCode::Char('x'), Mod::CONTROL),
        ChatKey::Pass
    ));
    assert!(matches!(
        press(KeyContext::Settings, KeyCode::Char('y'), Mod::NONE),
        ChatKey::Pass
    ));
    assert!(matches!(
        press(menu, KeyCode::Char('t'), Mod::CONTROL),
        ChatKey::Confirm(ConfirmKey::NextField)
    ));
}

#[test]
fn select_bindings_protect_text_fields_and_resolve_modified_chords() {
    let mut bindings = Keybindings::default();
    bindings.apply(&serde_json::json!({
        "context":"Select",
        "bindings":{
            "up": null,
            "q": "select:cancel",
            "z": "select:cancel",
            "ctrl+q": "select:cancel",
            "ctrl+x q": "select:cancel",
            "ctrl+x n": "select:next"
        }
    }));
    let list = KeyContext::Select { text_field: false };
    let field = KeyContext::Select { text_field: true };
    let mut chord = ChatChord::default();
    let mut press = |context, key, modifiers| {
        chord.accept(
            &bindings,
            KeyEvent::new(key, modifiers),
            Instant::now(),
            context,
        )
    };
    use KeyModifiers as Mod;
    assert!(matches!(
        press(list, KeyCode::Up, Mod::NONE),
        ChatKey::Select(SelectKey::Unbound)
    ));
    assert!(matches!(
        press(list, KeyCode::Char('q'), Mod::NONE),
        ChatKey::Select(SelectKey::Cancel)
    ));
    assert!(matches!(
        press(field, KeyCode::Char('q'), Mod::NONE),
        ChatKey::Pass
    ));
    assert!(matches!(
        press(KeyContext::QuestionAnswer, KeyCode::Char('q'), Mod::NONE),
        ChatKey::Pass
    ));
    assert!(matches!(
        press(KeyContext::QuestionAnswer, KeyCode::Char('q'), Mod::CONTROL),
        ChatKey::Select(SelectKey::Cancel)
    ));
    assert!(matches!(
        press(KeyContext::ExternalEditor, KeyCode::Char('q'), Mod::CONTROL),
        ChatKey::Pass
    ));
    for (context, second, action) in [
        (list, 'n', SelectKey::Next),
        (field, 'n', SelectKey::Next),
        (KeyContext::QuestionAnswer, 'q', SelectKey::Cancel),
    ] {
        assert!(matches!(
            press(context, KeyCode::Char('x'), Mod::CONTROL),
            ChatKey::Waiting
        ));
        assert!(
            matches!(press(context, KeyCode::Char(second), Mod::NONE), ChatKey::Select(found) if found == action)
        );
    }
    assert!(matches!(
        press(KeyContext::QuestionAnswer, KeyCode::Char('x'), Mod::CONTROL),
        ChatKey::Waiting
    ));
    assert!(matches!(
        press(KeyContext::QuestionAnswer, KeyCode::Char('z'), Mod::NONE),
        ChatKey::Pass
    ));
}

#[test]
fn transcript_shortcuts_use_local_bindings_and_filter_fullscreen_toggle_chords() {
    let mut bindings = Keybindings::default();
    bindings.apply(&serde_json::json!({
        "context":"Transcript",
        "bindings":{
            "q":null,
            "ctrl+x q":"transcript:exit",
            "ctrl+x t":"transcript:toggleShowAll"
        }
    }));
    let stroke = |ch, modifiers| Stroke(KeyCode::Char(ch), modifiers);
    let control_x = stroke('x', KeyModifiers::CONTROL);
    let q = stroke('q', KeyModifiers::NONE);
    let t = stroke('t', KeyModifiers::NONE);
    assert!(matches!(
        bindings.match_context(&[q], KeyContext::Transcript),
        ChatKey::Pass
    ));
    assert!(matches!(
        bindings.match_context(&[control_x], KeyContext::TranscriptAndScroll),
        ChatKey::Waiting
    ));
    assert!(matches!(
        bindings.match_context(&[control_x, q], KeyContext::TranscriptAndScroll),
        ChatKey::Transcript(TranscriptKey::Exit)
    ));
    assert!(matches!(
        bindings.match_context(&[control_x, t], KeyContext::Transcript),
        ChatKey::Transcript(TranscriptKey::ToggleShowAll)
    ));
    for context in [KeyContext::Chat, KeyContext::TranscriptAndScroll] {
        assert!(matches!(
            bindings.match_context(&[control_x, t], context),
            ChatKey::Pass
        ));
    }
}

#[test]
fn external_editor_fields_keep_typing_and_follow_modified_chat_bindings() {
    let mut bindings = Keybindings::default();
    bindings.apply(&serde_json::json!({
        "context":"Chat",
        "bindings":{
            "o":"chat:externalEditor",
            "ctrl+g":null,
            "ctrl+p":"chat:externalEditor",
            "ctrl+x e":"chat:externalEditor"
        }
    }));
    let mut chord = ChatChord::default();
    let mut press = |ch, modifiers| {
        chord.accept(
            &bindings,
            KeyEvent::new(KeyCode::Char(ch), modifiers),
            Instant::now(),
            KeyContext::ExternalEditor,
        )
    };
    assert!(matches!(press('o', KeyModifiers::NONE), ChatKey::Pass));
    assert!(matches!(press('g', KeyModifiers::CONTROL), ChatKey::Pass));
    assert!(matches!(press('k', KeyModifiers::CONTROL), ChatKey::Pass));
    assert!(matches!(
        press('p', KeyModifiers::CONTROL),
        ChatKey::ExternalEditor
    ));
    for second in [KeyModifiers::NONE, KeyModifiers::CONTROL] {
        assert!(matches!(
            press('x', KeyModifiers::CONTROL),
            ChatKey::Waiting
        ));
        assert!(matches!(press('e', second), ChatKey::ExternalEditor));
    }
}

#[test]
fn a_single_uppercase_letter_means_the_shifted_key() {
    let shifted = parse_sequence("G").unwrap();
    assert!(shifted == parse_sequence("shift+g").unwrap());
    assert!(shifted != parse_sequence("g").unwrap());
    for (upper, lower) in [("CTRL+X", "ctrl+x"), ("ctrl+K", "ctrl+k")] {
        assert!(parse_sequence(upper).unwrap() == parse_sequence(lower).unwrap());
    }
}

#[test]
fn a_redraw_chord_waits_for_its_second_key_outside_the_chat_context() {
    let mut bindings = Keybindings::default();
    bindings.apply(&json!({
        "context":"Chat", "bindings":{"ctrl+x r":"chat:clearScreen"}
    }));
    let redraw = parse_sequence("ctrl+x r").unwrap();
    for context in [KeyContext::Redraw, KeyContext::HistorySearch] {
        assert!(bindings.match_context(&redraw[..1], context) == ChatKey::Waiting);
        assert!(bindings.match_context(&redraw, context) == ChatKey::Redraw);
    }
}

#[test]
fn the_jump_to_bottom_key_follows_the_scroll_bindings() {
    let root = noa_code_tools::tempdir().unwrap();
    let hint = |bindings: &str| {
        std::fs::write(
            root.path().join("keybindings.json"),
            format!(r#"{{"bindings":[{{"context":"Scroll","bindings":{bindings}}}]}}"#),
        )
        .unwrap();
        let mut chat = ChatInput::with_config(Some(root.path().to_owned()));
        assert_eq!(chat.refresh_notice(), None);
        chat.scroll_bottom_hint()
    };
    assert_eq!(hint("{}").as_deref(), Some("Ctrl+End"));
    assert_eq!(hint(r#"{"ctrl+end":null}"#), None);
    assert_eq!(
        hint(r#"{"ctrl+end":null,"ctrl+b":"scroll:bottom"}"#).as_deref(),
        Some("Ctrl+B")
    );
}
