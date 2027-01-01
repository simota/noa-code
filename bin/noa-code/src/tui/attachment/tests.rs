use super::*;
use serde_json::json;

#[test]
fn attached_goal_events_update_the_header_and_keep_evaluation_notices() {
    let mut view = View::default();
    view.output(&json!({"type":"system","subtype":"goal_state","started_at_ms":250}));
    let elapsed = view.goal.elapsed("Running", Some(72_250));
    assert_eq!(
        goal_heading("Fixture", "Running", elapsed, 60),
        "Fixture · Running · Goal active · 1m 12s"
    );
    assert_eq!(
        goal_heading("Fixture", "Idle", elapsed, 16),
        "Idle · Goal 1:12"
    );
    view.output(&crate::goal::notice(
        "Goal still active: six tests are pending.".into(),
    ));
    view.output(&crate::goal::notice(
        "Goal achieved: all six tests passed.".into(),
    ));
    view.output(&json!({"type":"system","subtype":"goal_state","started_at_ms":null}));
    let elapsed = view.goal.elapsed("Idle", Some(75_250));
    assert_eq!(
        goal_heading("Fixture", "Idle", elapsed, 60),
        "Fixture · Idle"
    );
    assert!(
        view.lines
            .iter()
            .any(|line| line.text == "Goal still active: six tests are pending.")
    );
    assert!(
        view.lines
            .iter()
            .any(|line| line.text == "Goal achieved: all six tests passed.")
    );
}

#[test]
fn attached_side_panel_detaches_while_pending_and_renders_the_answer_on_return() {
    let mut view = View::default();
    view.show_side_snapshot(Snapshot {
        open: true,
        pending: Some("Where is the file?".into()),
        ..Snapshot::default()
    });
    let mut rendered = Vec::new();
    let (panel, state) = view.side_panel.as_mut().unwrap();
    panel
        .write_screen(&state.exchanges, &mut rendered, (100, 10))
        .unwrap();
    let screen = String::from_utf8(rendered).unwrap();
    assert!(screen.contains("Where is the file?"));
    assert!(screen.contains("Waiting for the side answer"));
    let left = Event::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert!(view.side_input(left, &mut Vec::new()).unwrap());
    assert!(!view.side_dismissed);

    let mut reattached = View {
        max_prose_width: Some(40),
        ..View::default()
    };
    let answer = "Prose begins with a series of words that should end on another row.";
    reattached.show_side_snapshot(Snapshot {
        open: true,
        exchanges: VecDeque::from([("Where is the file?".into(), answer.into())]),
        ..Snapshot::default()
    });
    let mut rendered = Vec::new();
    let (panel, state) = reattached.side_panel.as_mut().unwrap();
    panel
        .write_screen(&state.exchanges, &mut rendered, (100, 10))
        .unwrap();
    let screen = String::from_utf8(rendered).unwrap();
    assert!(
        screen.contains("Prose begins with a series of words that\r\nshould end on another row.")
    );
    assert_eq!(state.exchanges[0].1, answer);
    assert!(screen.contains("← agents"));
}

#[test]
fn attached_footer_links_follow_worker_turns_and_local_clear() {
    let rule = json!({
        "type":"regex","pattern":"BUG-(?<id>[0-9]+)","url":"https://bugs.example/{id}"
    });
    let links = super::super::footer_links::Shared::new(std::iter::once(&rule)).unwrap();
    let mut view = View {
        footer_links: Some(links.clone()),
        ..View::default()
    };
    view.output(&json!({"type":"user","message":{"content":[
        {"type":"text","text":"User prompt BUG-99"},
        {"type":"tool_result","content":[{"type":"text","text":"Read BUG-20"}]},
    ]}}));
    view.output(&json!({"type":"assistant","message":{"content":[
        {"type":"text","text":"Found BUG-31"},
    ]}}));
    assert!(links.badges().is_empty());
    view.output(&json!({"type":"result","subtype":"success","is_error":false}));
    assert_eq!(
        links
            .badges()
            .iter()
            .map(|badge| badge.label.as_str())
            .collect::<Vec<_>>(),
        ["BUG-20", "BUG-31"]
    );
    view.output(&json!({"type":"result","subtype":"success","local_command":"clear"}));
    assert!(links.badges().is_empty());
}

#[test]
fn attached_turn_duration_renders_stored_elapsed_time_in_chat_and_focus() {
    let mut view = View {
        show_turn_duration: true,
        ..View::default()
    };
    view.output(&json!({
        "type":"result",
        "result":"A saved answer.",
        "is_error":false,
        "stop_reason":"end_turn",
        "duration_ms":66_500
    }));
    assert_eq!(
        view.lines.back().map(|line| line.text.as_str()),
        Some("1m 6s elapsed")
    );
    view.focus.toggle().unwrap();
    assert!(
        view.visible_output(80, 10)
            .1
            .rows
            .iter()
            .any(|row| row.text == "1m 6s elapsed")
    );
    view.output(&json!({
        "type":"result",
        "result":"A reply with duration disabled by the worker.",
        "is_error":false,
        "stop_reason":"end_turn",
        "duration_ms":66_500,
        "noa_show_turn_duration":false
    }));
    assert!(view.turn_summary.is_none());
    assert_eq!(
        view.lines.back().map(|line| line.text.as_str()),
        Some("A reply with duration disabled by the worker.")
    );
    view.output(&json!({
        "type":"result",
        "result":"Too many requests.",
        "is_error":true,
        "stop_reason":"stop_sequence",
        "duration_ms":8_000
    }));
    assert!(view.turn_summary.is_none());
    assert_eq!(
        view.lines.back().map(|line| line.text.as_str()),
        Some("Too many requests.")
    );
}

#[test]
fn attached_output_replaces_streaming_text_with_one_final_reply() {
    let mut view = View::default();
    for text in ["partial ", "reply"] {
        view.output(&json!({
            "type":"stream_event",
            "event":{"delta":{"type":"text_delta","text":text}},
        }));
    }
    assert_eq!(view.streaming, "partial reply");
    view.output(&json!({"type":"assistant","message":{"content":[
        {"type":"text","text":"partial reply"},
        {"type":"tool_use","name":"Read"},
    ]}}));
    view.output(&json!({"type":"result","result":"partial reply"}));
    assert!(view.streaming.is_empty());
    assert_eq!(
        view.lines
            .iter()
            .map(|line| (line.text.as_str(), line.color))
            .collect::<Vec<_>>(),
        [("partial reply", Color::White), ("Read", Color::Cyan)]
    );
}

#[test]
fn attached_pause_holds_a_position_inside_the_reply_as_it_becomes_final() {
    let mut view = View::default();
    let first = (0..12)
        .map(|n| format!("Streaming row {n:02}\n"))
        .collect::<String>();
    view.output(&json!({
        "type":"stream_event",
        "event":{"delta":{"type":"text_delta","text":first}},
    }));
    view.visible_output(40, 4);
    view.scroll.action = ScrollAction::Move(-4);
    let held = view.visible_output(40, 4).1;
    assert!(held.below);
    view.output(&json!("Local status while streaming"));
    view.output(&json!({
        "type":"stream_event",
        "event":{"delta":{"type":"text_delta","text":"More text\n"}}
    }));
    assert_eq!(view.visible_output(40, 4).1.rows, held.rows);
    view.output(&json!({"type":"assistant","message":{"content":[
        {"type":"text","text":format!("{first}More text\n")},
    ]}}));
    assert_eq!(view.visible_output(40, 4).1.rows, held.rows);
}

#[test]
fn attached_pause_stays_on_the_oldest_retained_row_when_history_is_trimmed() {
    let mut view = View::default();
    let initial = (0..OUTPUT_LINES)
        .map(|n| format!("Retained row {n:03}\n"))
        .collect::<String>();
    view.push(&initial, Color::White);
    view.scroll.action = ScrollAction::Start;
    assert_eq!(
        view.visible_output(40, 4).1.rows[0].text,
        "Retained row 000"
    );
    view.push("New row one\nNew row two", Color::White);
    let held = view.visible_output(40, 4).1;
    assert_eq!(held.rows[0].text, "Retained row 002");
    assert!(held.below);
}

#[test]
fn attached_scroll_header_tracks_a_replayed_prompt_until_its_start_is_evicted() {
    let mut view = View::default();
    view.output(&json!({
        "type":"user", "isReplay":true, "message":{"content":[
            {"type":"text","text":"\nLive background question"},
            {"type":"text","text":"Question continuation"}
        ]}
    }));
    let streaming: String = (0..12)
        .map(|row| format!("Streaming output {row:02}\n"))
        .collect();
    view.output(&json!({
        "type":"stream_event", "event":{"delta":{"type":"text_delta","text":streaming}}
    }));
    view.scroll.action = ScrollAction::Start;
    view.visible_output(80, 4);
    view.scroll.action = ScrollAction::Move(2);
    let middle = view.visible_output(80, 4).1;
    assert_eq!(middle.rows[0].text, "You › Question continuation");
    assert!(middle.previous_prompt.is_none());

    view.scroll.action = ScrollAction::Move(1);
    let scrolled = view.visible_output(80, 4).1;
    assert_eq!(scrolled.rows[0].text, "Streaming output 00");
    let target = RowPosition::line(0);
    assert_eq!(
        scrolled.previous_prompt,
        Some((
            target,
            "↑ Previous prompt · Live background question".into()
        ))
    );
    view.scroll.reveal(target);
    let revealed = view.visible_output(80, 4).1;
    assert_eq!(revealed.rows[1].text, "Live background question");
    assert!(revealed.previous_prompt.is_none());

    view.output(&json!({"type":"assistant","message":{"content":[
        {"type":"text","text":"Replaced streaming output\n".repeat(OUTPUT_LINES)}
    ]}}));
    let trimmed = view.visible_output(80, 4).1;
    assert_eq!(trimmed.rows[0].text, "Replaced streaming output");
    assert!(trimmed.previous_prompt.is_none());
}

#[test]
fn attached_scroll_header_omits_replays_of_local_commands() {
    let mut view = View::default();
    view.output(&json!({
        "type":"user", "isReplay":true, "uuid":"user-model-input",
        "message":{"content":"Ordinary prompt"}
    }));
    view.output(&json!({"type":"result","user_message_uuid":"user-model-input"}));
    view.output(&json!({
        "type":"user", "isReplay":true, "uuid":"user-local-command",
        "message":{"content":"/color green"}
    }));
    view.output(&json!({
        "type":"result", "user_message_uuid":"other-input", "local_command":"color"
    }));
    assert_eq!(
        view.prompt_above(RowPosition::line(2), 80),
        Some((
            RowPosition::line(1),
            "↑ Previous prompt · /color green".into()
        ))
    );
    view.output(&json!({
        "type":"result", "user_message_uuid":"user-local-command", "local_command":"color"
    }));
    assert_eq!(view.lines[1].text, "You › /color green");
    assert_eq!(
        view.prompt_above(RowPosition::line(2), 80),
        Some((
            RowPosition::line(0),
            "↑ Previous prompt · Ordinary prompt".into()
        ))
    );
}

#[test]
fn attached_auto_scroll_off_remains_paused_after_a_jump() {
    let mut view = View {
        follow_disabled: true,
        ..View::default()
    };
    view.push("One\nTwo\nThree\nFour", Color::White);
    let before = view.visible_output(40, 3).1;
    view.push("New one\nNew two\nNew three", Color::White);
    let held = view.visible_output(40, 3).1;
    assert_eq!(held.rows, before.rows);
    assert!(held.below);
    view.scroll.action = ScrollAction::End;
    let latest = view.visible_output(40, 3).1;
    assert_eq!(latest.rows[0].text, "New one");
    view.push("New four", Color::White);
    assert_eq!(view.visible_output(40, 3).1.rows, latest.rows);
}

#[test]
fn issue_links_in_attached_replies_keep_code_and_user_text_plain() {
    let mut view = View {
        issue_host: issue_links::Host::new("gitlab.com".into()),
        ..View::default()
    };
    view.output(&json!({"type":"user","isReplay":true,"message":{"content":"team/app#21"}}));
    view.output(&json!({"type":"assistant","message":{"content":[
        {"type":"text","text":"See team/app#42.\n~~~\n"},
        {"type":"text","text":"team/app#43\n~~~\nLast team/ap"},
        {"type":"text","text":"p#44."}
    ]}}));
    view.output(&json!({"type":"result","result":"See team/app#42.\n~~~\nteam/app#43\n~~~\nLast team/app#44."}));
    let links: Vec<_> = view.lines.iter().flat_map(|row| &row.links).collect();
    assert_eq!(links.len(), 3);
    assert_eq!(links[0].url, "https://gitlab.com/team/app/-/issues/42");
    assert_eq!(links[1].url, "https://gitlab.com/team/app/-/issues/44");
    assert_eq!(links[2].url, links[1].url);
}

#[test]
fn recalled_chat_input_waits_in_its_own_editor_during_an_approval() {
    let mut view = View {
        recall_request: Some("recall".into()),
        ..View::default()
    };
    view.draft.insert("existing draft");
    view.sync_approval(Some("approval"));
    view.draft.insert("y");
    view.receive_recall(&json!({"response":{"recalled":["queued"]}}), |_| {
        unreachable!("plain drafts have no clipboard reference")
    });
    assert_eq!(view.draft.text(), ['y']);
    view.sync_approval(None);
    assert_eq!(
        view.draft.text().iter().collect::<String>(),
        "queued\nexisting draft"
    );
}

#[test]
fn an_approval_draft_never_applies_to_a_different_request() {
    let mut view = View::default();
    view.sync_approval(Some("first"));
    view.draft.insert("y");
    view.sync_approval(Some("next"));
    assert!(view.draft.text().is_empty());
    assert_eq!(view.approval.as_deref(), Some("next"));
    view.draft.recall(true);
    assert!(view.draft.text().is_empty());
}

#[test]
fn a_stopped_session_cancels_every_request_it_can_no_longer_answer() {
    let mut view = View {
        recall_request: Some("recall".into()),
        ..View::default()
    };
    assert!(!view.cancel_stopped_requests(AttachmentState::Running));
    assert!(view.recall_request.is_some());
    assert!(view.cancel_stopped_requests(AttachmentState::Stopped));
    assert!(view.recall_request.is_none());
    assert_eq!(view.notice, "This session has stopped.");
    view.notice.clear();
    assert!(!view.cancel_stopped_requests(AttachmentState::Stopped));
    assert!(view.notice.is_empty());
}
