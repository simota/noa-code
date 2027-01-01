use super::*;

#[test]
fn clipboard_image_chips_keep_their_positions_through_editing_and_recall() {
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let second = Image::from_base64("image/png", "Yg==").unwrap();
    let mut editor = Editor::default();
    editor.insert("Before\u{200b} after");
    editor.home();
    for _ in 0..8 {
        editor.right();
    }
    editor.insert_image(image.clone()).unwrap();
    editor.left();
    editor.insert_image(second.clone()).unwrap();
    editor.backspace();
    editor.undo();
    editor.clean_submission(true);
    let draft = editor.take_queued();
    editor.insert("tail");
    editor.recall_queued(vec![draft]);
    assert_eq!(
        editor.take_queued().input_blocks(),
        [
            Block::Text("Before ".into()),
            Block::Image(second),
            Block::Image(image),
            Block::Text("after\ntail".into()),
        ]
    );
    editor.insert("[Image #1]");
    assert!(editor.take_queued().input_blocks().is_empty());
}

#[test]
fn clipboard_stash_roundtrip_keeps_images_and_remaps_the_cursor() {
    let first = Image::from_base64("image/png", "YQ==").unwrap();
    let second = Image::from_base64("image/webp", "Yg==").unwrap();
    let mut editor = Editor::default();
    editor.insert("前");
    editor.insert_paste("discard-first");
    editor.insert_image(first.clone()).unwrap();
    editor.insert_paste("discard-second");
    editor.insert("中");
    editor.insert_image(second.clone()).unwrap();
    editor.insert("後");
    editor.left();
    let stored = StashRecord::new(&editor.draft()).unwrap().object();
    assert_eq!(stored["text"], "前[Image #1]中[Image #2]後");
    assert_eq!(stored["cursor"], 22);
    let record = StashRecord::read(&serde_json::to_vec(&stored).unwrap()).unwrap();
    let mut restored = Editor::default();
    restored.restore(record.into_draft());
    restored.insert("編集");
    assert_eq!(
        restored.take_queued().input_blocks(),
        [
            Block::Text("前".into()),
            Block::Image(first),
            Block::Text("中".into()),
            Block::Image(second),
            Block::Text("編集後".into()),
        ]
    );

    let mut corrupt = Value::Object(stored);
    corrupt["images"][1]["range"] = json!([1, 11]);
    assert!(StashRecord::read(&serde_json::to_vec(&corrupt).unwrap()).is_err());
}

#[test]
fn unavailable_clipboard_history_leaves_the_original_text_editable() {
    let records = [1, 2].map(|offset| noa_code_agent::RecalledPrompt {
        text: "Keep [Image #1]".into(),
        clipboard: Some(noa_code_agent::RecalledClipboard {
            run: Some("286715fb-4698-41e3-89ff-adede1ab2054".into()),
            offset,
            length: 200,
        }),
    });
    let directory = noa_code_tools::tempdir().unwrap();
    let missing: Arc<Path> = directory.path().join("missing-conversation.jsonl").into();
    let mut editor = Editor::with_session_history(
        records
            .iter()
            .map(|record| QueuedDraft::from_history(record, Some(missing.clone())))
            .collect(),
    );
    assert_eq!(editor.history().len(), 2);
    editor.recall(true);
    editor.insert(" as text");
    let draft = editor.take_queued();
    assert_eq!(draft.text, "Keep [Image #1] as text");
    assert!(draft.input_blocks().is_empty());
}

#[test]
fn sent_clipboard_history_restores_adjacent_images_and_ignores_hook_text() {
    let first = Image::from_base64("image/png", "YQ==").unwrap();
    let second = Image::from_base64("image/gif", "Yg==").unwrap();
    let prompt = "参照 [Image #1]\t[Image #1]\n [Image #2] note";
    let draft = QueuedDraft::from_sent_prompt(
        prompt.into(),
        &[
            Block::ModelContext("workspace context".into()),
            Block::Text(format!("{INTERRUPTED_TURN_CONTEXT}\n\n参照 [Image #1]\t")),
            Block::Image(first.clone()),
            Block::Image(second.clone()),
            Block::Text(" note".into()),
            Block::Text("hook instructions".into()),
        ],
    );
    assert_eq!(draft.text, prompt);
    assert_eq!(
        draft.input_blocks(),
        [
            Block::Text("参照 [Image #1]\t".into()),
            Block::Image(first),
            Block::Image(second),
            Block::Text(" note".into()),
        ]
    );
}

#[test]
fn sent_image_only_prompt_can_be_restored_after_environment_and_handoff_context() {
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let environment = "<environment>\nworking directory: /work\n</environment>";
    for prefix in [
        environment.to_owned(),
        format!("{environment}\n\n{HANDOFF_START}Earlier context{HANDOFF_END}"),
    ] {
        let draft = QueuedDraft::from_sent_prompt(
            "\t[Image #5]\n".into(),
            &[Block::Text(prefix), Block::Image(image.clone())],
        );
        assert_eq!(draft.input_blocks(), [Block::Image(image.clone())]);
    }
}

#[test]
fn sent_clipboard_history_keeps_literal_labels_when_blocks_do_not_match() {
    let text = "Literal [Image #1]";
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let draft = QueuedDraft::from_sent_prompt(
        text.into(),
        &[Block::Text(text.into()), Block::Image(image)],
    );
    assert_eq!(draft.text, text);
    assert!(!draft.has_images());
}

#[test]
fn archived_clipboard_history_rejects_a_different_image_in_the_saved_position() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, TaskInput};
    use noa_code_core::{Message, Role};

    let directory = noa_code_tools::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let session = Session::create(
        &path,
        SessionConfig {
            cwd: directory.path().to_owned(),
            provider: "anthropic".into(),
            model: "test-model".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap();
    let text = "[Image #1]";
    let original = Image::from_base64("image/png", "YQ==").unwrap();
    let replacement = Image::from_base64("image/png", "Yg==").unwrap();
    let mut draft = QueuedDraft::from_sent_prompt(text.into(), &[Block::Image(original)]);
    draft.defer_sent_images(Arc::from(path.as_path()), 1);
    assert!(!draft.has_images());

    let mut journal = session.into_journal();
    journal.set_next_task(Some(TaskInput {
        text: text.into(),
        findings: None,
        handoff: None,
        checkpoint: None,
        message_uuid: None,
        turn_effort: None,
        invoked_skills: Vec::new(),
    }));
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Image(replacement)],
            },
            None,
        )
        .unwrap();
    let result = draft.saved_clipboard.unwrap().restore(text);
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::InvalidData));
}

#[test]
fn recalling_images_from_different_editors_keeps_distinct_labels_and_order() {
    let a = Image::from_base64("image/png", "YQ==").unwrap();
    let b = Image::from_base64("image/gif", "Yg==").unwrap();
    let c = Image::from_base64("image/webp", "Yw==").unwrap();
    let mut first = Editor::default();
    let mut second = Editor::default();
    let mut current = Editor::default();
    first.insert_image(a.clone()).unwrap();
    second.insert_image(b.clone()).unwrap();
    current.insert_image(c.clone()).unwrap();
    current.recall_queued(vec![first.take_queued(), second.take_queued()]);
    let draft = current.take_queued();
    assert_eq!(draft.text, "[Image #2]\n[Image #3]\n[Image #1]");
    assert_eq!(
        draft.input_blocks(),
        [Block::Image(a), Block::Image(b), Block::Image(c)]
    );
    current.restore_history(&draft);
    current
        .insert_image(Image::from_base64("image/png", "ZA==").unwrap())
        .unwrap();
    assert!(current.take().ends_with("[Image #4]"));
}

#[test]
fn external_editor_keeps_a_clipboard_image_at_its_new_position() {
    let image = Image::from_base64("image/png", "YQ==").unwrap();
    let mut editor = Editor::default();
    editor.insert_image(image.clone()).unwrap();
    editor.apply_external_edit("before [Image #1] after");
    editor.toggle_stash(None).unwrap();
    editor.toggle_stash(None).unwrap();
    assert_eq!(
        editor.take_queued().input_blocks(),
        [
            Block::Text("before ".into()),
            Block::Image(image),
            Block::Text(" after".into()),
        ]
    );
}

#[test]
fn recalling_queued_images_stops_at_the_total_for_one_prompt_and_keeps_the_rest_queued() {
    use crate::tui::pending_inputs::PendingInputs;

    let data = "YWFh".repeat(MAX_DRAFT_IMAGE_BYTES / 8);
    let draft = |text: &str| {
        let image = Image::from_base64("image/png", &data).unwrap();
        QueuedDraft::from_sent_prompt(
            format!("{text}[Image #1]"),
            &[Block::Text(text.into()), Block::Image(image)],
        )
    };
    let queue = PendingInputs::default();
    queue.lock().drafts.extend([
        draft("first "),
        draft("second "),
        draft("third "),
        QueuedDraft::plain("fourth".into()),
    ]);
    let mut limit = RecallLimit::new(0);
    let recalled = queue.recall(true, &mut limit);
    assert!(limit.reached());
    let texts = |drafts: &mut dyn Iterator<Item = &QueuedDraft>| {
        drafts.map(|draft| draft.text.clone()).collect::<Vec<_>>()
    };
    assert_eq!(
        texts(&mut recalled.iter()),
        ["first [Image #1]", "second [Image #1]"]
    );
    assert_eq!(
        texts(&mut queue.lock().drafts.iter()),
        ["third [Image #1]", "fourth"]
    );

    let mut editor = Editor::default();
    editor.recall_queued(recalled);
    assert_eq!(editor.image_bytes(), MAX_DRAFT_IMAGE_BYTES);
    let mut limit = RecallLimit::new(editor.image_bytes());
    assert!(queue.recall(false, &mut limit).is_empty());
    assert!(limit.reached());
    assert_eq!(queue.lock().drafts.len(), 2);

    editor.clear();
    let mut limit = RecallLimit::new(editor.image_bytes());
    assert_eq!(queue.recall(true, &mut limit).len(), 2);
    assert!(!limit.reached());
}
