use super::*;

#[test]
fn prompt_cleanup_remembers_the_cursor_and_paste_flags_for_undo() {
    let mut editor = Editor::default();
    editor.insert_paste("a\u{200b}b");
    editor.left();
    let cleaned = editor.clean_submission(true);
    assert!(matches!(
        cleaned,
        crate::tui::prompt_cleanup::Cleanup::Send(1)
    ));
    assert_eq!(editor.text(), &['a', 'b']);
    assert_eq!(editor.cursor(), 1);
    assert_eq!(editor.pasted, [true, true]);
    editor.undo();
    assert_eq!(editor.text(), &['a', '\u{200b}', 'b']);
    assert_eq!(editor.cursor(), 2);
    assert_eq!(editor.pasted, [true, true, true]);
}

#[test]
fn a_closing_colon_replaces_a_known_shortcode_before_the_cursor() {
    let mut editor = Editor::default();
    editor.insert("I :heart");
    editor.insert_char(':');
    assert!(editor.replace_emoji_shortcode());
    assert_eq!(editor.text().iter().collect::<String>(), "I ❤️");
    assert_eq!(editor.cursor(), editor.text().len());
    editor.insert(" at 10:30");
    editor.insert_char(':');
    assert!(!editor.replace_emoji_shortcode());
}

#[test]
fn a_shell_draft_neither_replaces_nor_suggests_emoji() {
    use crate::tui::mentions::matching_emoji;
    use crate::tui::prompt_keys::PromptMode;

    for mode in [PromptMode::Task, PromptMode::Working] {
        let mut editor = Editor::default();
        editor.insert("send :hea");
        assert!(!matching_emoji(&editor, mode).is_empty());
    }
    for lead in ["!", "  !"] {
        let mut editor = Editor::default();
        editor.insert(&format!("{lead}echo :hea"));
        assert!(matching_emoji(&editor, PromptMode::Task).is_empty());
        assert!(matching_emoji(&editor, PromptMode::Working).is_empty());
        editor.insert("rt");
        editor.insert_char(':');
        assert!(!editor.replace_emoji_shortcode());
        assert_eq!(
            editor.text().iter().collect::<String>(),
            format!("{lead}echo :heart:")
        );
    }
}

#[test]
fn repeating_a_collapsed_paste_expands_it_in_place_without_adding_another_copy() {
    let mut editor = Editor::default();
    let boundary = "🙂".repeat(400);
    editor.insert_agent_paste(&boundary);
    assert_eq!(editor.displayed_text(), boundary);
    editor.clear();

    let input = "one\r\n\ttwo\r\nthree\r\nfour";
    editor.insert("Lead ");
    editor.insert_agent_paste(input);
    editor.insert(" Tail");
    assert_eq!(editor.displayed_text(), "Lead [Pasted text #1] Tail");
    editor.home();
    assert_eq!(editor.cursor(), 0);
    editor.right();
    editor.insert_agent_paste(input);
    assert_eq!(
        editor.displayed_text(),
        "Lead one\n    two\nthree\nfour Tail"
    );
    assert_eq!(editor.cursor(), 1);
    assert_eq!(
        editor.draft().text.iter().collect::<String>(),
        "Lead one\n\ttwo\nthree\nfour Tail"
    );
    editor.undo();
    assert_eq!(editor.displayed_text(), "Lead [Pasted text #1] Tail");
}

#[test]
fn agent_paste_threshold_counts_utf16_units_instead_of_bytes() {
    let mut editor = Editor::default();
    editor.insert_agent_paste(&"藍".repeat(300));
    assert!(!editor.has_collapsed_pastes());
    editor.clear();
    editor.insert_agent_paste(&"🙂".repeat(401));
    assert_eq!(editor.displayed_text(), "[Pasted text #1]");
}

#[test]
fn editor_reference_can_be_edited_without_sending_it() {
    let draft = "\n# My heading\n[Image #1]";
    let buffer = reference_buffer("Original response", draft)
        .replace(REFERENCE_HEADING, "# Working notes")
        .replace("Original response", "Reference with annotations")
        .replace('\n', "\r\n");
    assert_eq!(edited_prompt(buffer).unwrap(), draft);
    assert_eq!(edited_prompt(draft.into()).unwrap(), draft);
    assert_eq!(
        edited_prompt(reference_buffer("Reference", "").trim_end().into()).unwrap(),
        ""
    );
    assert!(
        edited_prompt(reference_buffer("Reference", draft).replace(DRAFT_DIVIDER, "")).is_err()
    );
}

#[test]
fn edits_multiline_unicode_and_normalizes_paste() {
    let mut editor = Editor::default();
    editor.insert("日本語\r\n\told\u{1b}");
    assert!(editor.vertical(true, &editor.layout(80)));
    editor.backspace();
    editor.insert("文");
    editor.end();
    assert!(editor.vertical(false, &editor.layout(80)));
    editor.end();
    editor.insert("!");
    assert_eq!(editor.take(), "日本文\n    old!");
}

#[test]
fn history_restores_an_unsent_draft() {
    let mut editor = Editor::new(vec!["first".into(), "second".into()]);
    editor.insert("draft");
    editor.recall(true);
    editor.recall(true);
    assert_eq!(editor.text().iter().collect::<String>(), "first");
    editor.recall(false);
    editor.recall(false);
    assert_eq!(editor.take(), "draft");
}

#[test]
fn undo_restores_unicode_paste_provenance_and_a_backslash_continuation() {
    let mut editor = Editor::default();
    editor.insert("head");
    editor.insert_paste("根\\");
    editor.insert("-tail");
    editor.home();
    for _ in 0..6 {
        editor.right();
    }
    assert!(editor.newline_on_enter(false));
    assert_eq!(editor.text().iter().collect::<String>(), "head根\n-tail");
    editor.undo();
    assert_eq!(editor.text().iter().collect::<String>(), "head根\\-tail");
    assert_eq!(editor.cursor(), 6);
    assert_eq!(editor.pasted[4..6], [true, true]);
    editor.replace_range(4..6, "source");
    editor.undo();
    assert_eq!(editor.text().iter().collect::<String>(), "head根\\-tail");
    assert_eq!(editor.pasted[4..6], [true, true]);
}

#[test]
fn undo_groups_typing_and_keeps_a_drafts_edits_after_browsing_history() {
    let mut editor = Editor::new(vec!["submitted".into()]);
    let now = Instant::now();
    for (ch, delay) in [('a', 0), ('b', 50), ('c', 1_100)] {
        editor.replace(
            editor.cursor..editor.cursor,
            vec![ch],
            false,
            Some(now + Duration::from_millis(delay)),
        );
    }
    editor.left();
    editor.replace(
        0..1,
        vec!['根'],
        true,
        Some(now + Duration::from_millis(1_120)),
    );
    editor.recall(true);
    editor.undo();
    assert_eq!(editor.text().iter().collect::<String>(), "submitted");
    editor.recall(false);
    assert_eq!(editor.text().iter().collect::<String>(), "根bc");
    editor.undo();
    assert_eq!(editor.text().iter().collect::<String>(), "ab");
    assert_eq!(editor.cursor(), 2);
    assert_eq!(editor.pasted, [false, false]);
    editor.undo();
    assert!(editor.text().is_empty());
    editor.insert("unsent");
    assert_eq!(editor.take(), "unsent");
    editor.undo();
    assert!(editor.text().is_empty());
}

#[test]
fn cleared_history_keeps_ten_drafts_and_leaves_sent_prompts_available() {
    let mut editor = Editor::new(vec!["Sent before the drafts".into()]);
    for index in 0..12 {
        editor.insert(&format!("draft {index}"));
        editor.insert_paste(" pasted");
        editor.left();
        editor.remember_cleared_draft();
    }
    editor.remember("Sent after the drafts".into());
    editor.recall(true);
    assert_eq!(
        editor.text().iter().collect::<String>(),
        "Sent after the drafts"
    );
    for index in (2..12).rev() {
        editor.recall(true);
        let text = format!("draft {index} pasted");
        assert_eq!(editor.text().iter().collect::<String>(), text);
        assert_eq!(editor.cursor(), text.chars().count() - 1);
        assert!(editor.pasted[editor.cursor()]);
    }
    editor.recall(true);
    assert_eq!(editor.take(), "Sent before the drafts");
}
#[test]
fn recalled_entries_keep_paste_provenance_cursor_and_individual_history() {
    let mut editor = Editor::default();
    editor.insert("first");
    editor.insert_paste("-paste");
    let first = editor.take_queued();
    editor.insert("second");
    let second = editor.take_queued();
    editor.insert("draft-");
    editor.insert_paste("end");
    editor.left();

    editor.recall_queued(vec![first, second]);
    editor.insert("X");
    let draft = editor.draft();
    assert_eq!(
        draft.text.iter().collect::<String>(),
        "first-paste\nsecond\ndraft-enXd"
    );
    assert_eq!(
        StashRecord::new(&draft).unwrap().text,
        "first\nsecond\ndraft-X"
    );

    editor.clear();
    editor.recall(true);
    assert_eq!(editor.text().iter().collect::<String>(), "second");
    editor.recall(true);
    assert_eq!(editor.text().iter().collect::<String>(), "first-paste");
    assert_eq!(StashRecord::new(&editor.draft()).unwrap().text, "first");
}

fn vim_editor(text: &str, keys: &str) -> Editor {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let root = noa_code_tools::tempdir().unwrap();
    let settings = crate::settings::Settings::load_with_managed(
        root.path(),
        None,
        noa_code_agent::InstructionSources::ALL,
        Some(crate::settings::read_override(r#"{"editorMode":"vim"}"#.as_ref()).unwrap()),
        &root.path().join("managed"),
    )
    .unwrap();
    let mut editor = Editor::default();
    editor.insert(text);
    editor.sync_vim(&settings.vim_preferences());
    for ch in keys.chars() {
        let key = if ch == '\x1b' {
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        } else {
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)
        };
        let layout = editor.layout(80);
        if let crate::tui::VimKey::Pass(key) = editor.vim_key(key, &layout)
            && let KeyCode::Char(ch) = key.code
        {
            editor.insert_char(ch);
        }
    }
    editor
}

#[test]
fn vim_counts_reach_over_lines_for_the_line_end_commands() {
    let text = "one\ntwo\nthree\nfour";
    for (keys, expected) in [
        ("\x1bgg2D", "\nthree\nfour"),
        ("\x1bgg2Cx", "x\nthree\nfour"),
        ("\x1bgg2Sx", "x\nthree\nfour"),
        ("\x1bggD", "\ntwo\nthree\nfour"),
    ] {
        let editor = vim_editor(text, keys);
        assert_eq!(
            editor.text().iter().collect::<String>(),
            expected,
            "{keys:?}"
        );
    }
}

#[test]
fn recalling_history_while_inserting_forgets_the_unfinished_vim_insertion() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let mut editor = vim_editor("", "");
    editor.remember("ls".into());
    editor.insert("a much longer draft");
    assert!(editor.recall(true));
    let layout = editor.layout(80);
    editor.vim_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE), &layout);
    assert_eq!(editor.text().iter().collect::<String>(), "ls");
}
