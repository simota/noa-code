use super::*;

#[test]
fn readline_word_movement_and_cuts_follow_path_boundaries() {
    let mut editor = Editor::default();
    editor.insert("src/utils/foo.ts");
    for (code, modifier, cursor) in [
        (KeyCode::Char('b'), KeyModifiers::ALT, 14),
        (KeyCode::Char('b'), KeyModifiers::ALT, 10),
        (KeyCode::Char('f'), KeyModifiers::ALT, 13),
        (KeyCode::Char('d'), KeyModifiers::ALT, 13),
        (KeyCode::Backspace, KeyModifiers::CONTROL, 10),
    ] {
        let key = KeyEvent::new(code, modifier);
        editor.track_kill_sequence(&Event::Key(key));
        assert_eq!(editor.edit_readline(key), Some(Ok(true)));
        assert_eq!(editor.cursor(), cursor);
    }
    assert_eq!(editor.text().iter().collect::<String>(), "src/utils/");
    let yank = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    editor.track_kill_sequence(&Event::Key(yank));
    assert_eq!(editor.edit_readline(yank), Some(Ok(true)));
    assert_eq!(editor.take(), "src/utils/foo.ts");
}

#[test]
fn readline_word_movement_and_cuts_keep_image_chips_and_folded_pastes_whole() {
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let mut editor = Editor::default();
    editor.insert("go");
    editor.insert_image(image.clone()).unwrap();
    let pasted = "..\n..\n..\n..";
    editor.insert_agent_paste(pasted);
    editor.insert("next");
    editor.home();
    let forward = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT);
    let chip_end = "go[Image #1]".len();
    for cursor in [2, chip_end, chip_end + pasted.len()] {
        editor.track_kill_sequence(&Event::Key(forward));
        assert_eq!(editor.edit_readline(forward), Some(Ok(true)));
        assert_eq!(editor.cursor(), cursor);
    }
    for modifier in [KeyModifiers::ALT, KeyModifiers::CONTROL] {
        let key = KeyEvent::new(KeyCode::Backspace, modifier);
        editor.track_kill_sequence(&Event::Key(key));
        assert_eq!(editor.edit_readline(key), Some(Ok(true)));
    }
    assert_eq!(editor.text().iter().collect::<String>(), "gonext");
    let yank = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    editor.track_kill_sequence(&Event::Key(yank));
    assert_eq!(editor.edit_readline(yank), Some(Ok(true)));
    assert!(editor.has_collapsed_pastes());
    assert_eq!(
        editor.take_queued().input_blocks(),
        [
            Block::Text("go".into()),
            Block::Image(image),
            Block::Text(format!("{pasted}next")),
        ],
    );
}

#[test]
fn joined_leftward_cuts_restore_whole_image_chips_and_original_paste_flags() {
    let first = Image::from_base64("image/png", "YQ==").unwrap();
    let second = Image::from_base64("image/png", "Yg==").unwrap();
    let mut editor = Editor::default();
    editor.insert_paste("参照 ");
    editor.insert_image(first.clone()).unwrap();
    editor.insert(" and ");
    editor.insert_image(second.clone()).unwrap();
    let word = editor.cut_previous_word();
    assert_eq!(word.input_blocks(), [Block::Image(second.clone())]);
    let cut = editor.cut_from_line_start().join_cut(word);
    assert!(editor.text().is_empty());

    editor.insert(" before");
    editor.home();
    editor
        .yank(cut.clone(), editor.cursor..editor.cursor)
        .unwrap();
    assert_eq!(&editor.pasted[..3], [true; 3]);
    assert_eq!(
        editor.clipboard_draft().unwrap().input_blocks(),
        [
            Block::Text("参照 ".into()),
            Block::Image(first),
            Block::Text(" and ".into()),
            Block::Image(second),
            Block::Text(" before".into()),
        ]
    );
    editor.undo();
    assert_eq!(editor.take(), " before");
    assert!(!editor.has_images());
}

#[test]
fn joined_forward_cuts_restore_a_newline_and_the_following_image() {
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let mut editor = Editor::default();
    editor.insert("Keep\n");
    editor.insert_image(image.clone()).unwrap();
    editor.insert(" End");
    editor.home();
    editor.left();
    let cut = editor.cut_to_line_end().join_cut(editor.cut_to_line_end());

    editor.insert(" additional");
    editor
        .yank(cut.clone(), editor.cursor..editor.cursor)
        .unwrap();
    assert_eq!(
        editor.take_queued().input_blocks(),
        [
            Block::Text("Keep additional\n".into()),
            Block::Image(image),
            Block::Text(" End".into())
        ]
    );
}

#[test]
fn byte_0x08_is_backspace_by_default_and_a_word_delete_when_configured() {
    let mut editor = Editor::default();
    editor.insert("git commit");
    assert!(editor.control_h(false));
    assert_eq!(editor.text().iter().collect::<String>(), "git commi");
    assert!(editor.control_h(true));
    assert_eq!(editor.text().iter().collect::<String>(), "git ");
    let control_h = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
    editor.edit_readline(control_h).unwrap().unwrap();
    assert_eq!(editor.text().iter().collect::<String>(), "git");
}

#[test]
fn undo_keeps_the_original_typing_after_consecutive_word_cuts() {
    let mut editor = Editor::default();
    editor.insert_char('前');
    editor.insert_char(' ');
    editor.insert_char('後');
    let cut = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
    editor.edit_readline(cut).unwrap().unwrap();
    editor.edit_readline(cut).unwrap().unwrap();
    assert!(editor.text().is_empty());

    editor.undo();
    assert_eq!(editor.text().iter().collect::<String>(), "前 後");
    assert_eq!(editor.cursor(), 3);
    editor.undo();
    assert!(editor.text().is_empty());
}

#[test]
fn cycling_yanks_replaces_only_the_last_insertion_and_undo_restores_the_image() {
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let mut editor = Editor::default();
    editor.insert("前 src/utils/foo.ts");
    let kill_word = KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL);
    editor.edit_readline(kill_word).unwrap().unwrap();
    assert_eq!(editor.text(), &['前', ' ']);
    editor.insert_image(image.clone()).unwrap();
    editor.edit_readline(kill_word).unwrap().unwrap();

    editor.insert(" 後");
    editor.left();
    editor.left();
    let yank = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL);
    let cycle = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT);
    editor.edit_readline(yank).unwrap().unwrap();
    assert_eq!(
        editor.clipboard_draft().unwrap().input_blocks()[1],
        Block::Image(image.clone())
    );
    editor.edit_readline(cycle).unwrap().unwrap();
    assert_eq!(
        editor.text().iter().collect::<String>(),
        "前 src/utils/foo.ts 後"
    );
    assert!(!editor.has_images());
    editor.edit_readline(cycle).unwrap().unwrap();
    assert_eq!(editor.text().iter().collect::<String>(), "前 [Image #1] 後");
    editor.edit_readline(cycle).unwrap().unwrap();
    editor.undo();
    assert_eq!(
        editor.clipboard_draft().unwrap().input_blocks()[1],
        Block::Image(image)
    );

    editor.edit_readline(yank).unwrap().unwrap();
    let move_left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
    editor.track_kill_sequence(&Event::Key(move_left));
    editor.left();
    editor.edit_readline(cycle).unwrap().unwrap();
    assert_eq!(
        editor.text().iter().collect::<String>(),
        "前 [Image #1][Image #2] 後"
    );
}

#[test]
fn yanking_a_collapsed_paste_with_an_image_keeps_both_ranges_when_the_image_label_grows() {
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let mut editor = Editor::default();
    let input = "one\n\ttwo\nthree\nfour";
    editor.insert_image(image.clone()).unwrap();
    editor.insert_agent_paste(input);
    let cut = editor.take_queued();
    editor
        .yank(cut.clone(), editor.cursor..editor.cursor)
        .unwrap();
    editor.next_image = 9;
    editor
        .yank(cut.clone(), editor.cursor..editor.cursor)
        .unwrap();
    assert_eq!(
        editor.displayed_text(),
        "[Image #1][Pasted text #1][Image #10][Pasted text #2]"
    );
    let sent = editor.take_queued();
    let blocks = sent.input_blocks();
    assert_eq!(
        blocks,
        [
            Block::Image(image.clone()),
            Block::Text(input.into()),
            Block::Image(image),
            Block::Text(input.into())
        ]
    );
    assert!(QueuedDraft::read_clipboard_layout(&sent.clipboard_layout(), &blocks).is_some());
}

#[test]
fn yanking_an_image_respects_the_draft_size_limit_without_changing_the_prompt() {
    let image = Image::from_base64("image/png", &"YWFh".repeat(1_500_000)).unwrap();
    let mut editor = Editor::default();
    editor.insert_image(image.clone()).unwrap();
    let cut = editor.take_queued();
    editor
        .yank(cut.clone(), editor.cursor..editor.cursor)
        .unwrap();
    assert!(
        editor
            .yank(cut.clone(), editor.cursor..editor.cursor)
            .is_err()
    );
    let saved = editor.take_queued();
    assert_eq!(saved.text, "[Image #1]");
    assert_eq!(saved.input_blocks(), [Block::Image(image)]);
}
