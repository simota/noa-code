use crate::tui::file_preview;
use crate::tui::transcript::Transcript;
use crate::tui::transcript::fullscreen::{FullscreenScroll, ScrollAction};
use crate::tui::transcript::live::Live;
use crate::tui::transcript::rows::TranscriptRow;
use crate::tui::transcript::section::Kind;
use crate::tui::transcript::view::View;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::style::Color;
use noa_code_core::{Block, Message, Role};
use std::collections::HashSet;

#[test]
fn transcript_prompt_jumps_are_available_in_fullscreen() {
    let mut transcript = Transcript::default();
    for prompt in ["First prompt", "Second prompt", "Third prompt"] {
        transcript.push(Kind::Prompt, "You", prompt);
        transcript.push(Kind::Reply, "Assistant", &"Answer line\n".repeat(24));
    }
    let classic = View::conversation(false, false, false);
    let mut fullscreen = View::conversation(false, false, true);
    fullscreen.top = Some(0);
    let mut out = Vec::new();
    fullscreen
        .draw_screen(&transcript, &mut out, (80, 12))
        .unwrap();
    for (character, prompt) in [('}', 1), ('}', 2), ('{', 1), ('{', 0)] {
        let event = Event::Key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::SHIFT));
        assert!(classic.action(event.clone(), None).is_none());
        let action = fullscreen.action(event, None).unwrap();
        assert!(fullscreen.apply(&transcript, action).unwrap());
        fullscreen
            .draw_screen(&transcript, &mut out, (80, 12))
            .unwrap();
        assert_eq!(fullscreen.shown.start, fullscreen.prompts[prompt]);
    }
}

#[test]
fn fullscreen_transcript_scrolls_by_lines_half_pages_and_pages() {
    let mut transcript = Transcript::default();
    transcript.push(Kind::Reply, "Assistant", &"Scrollable line\n".repeat(40));
    let mut view = View::conversation(false, false, true);
    let mut out = Vec::new();
    view.draw_screen(&transcript, &mut out, (80, 12)).unwrap();

    for (character, modifiers, expected) in [
        ('g', KeyModifiers::NONE, 0),
        ('j', KeyModifiers::NONE, 1),
        ('d', KeyModifiers::CONTROL, 6),
        (' ', KeyModifiers::NONE, 16),
        ('k', KeyModifiers::NONE, 15),
        ('u', KeyModifiers::CONTROL, 10),
        ('b', KeyModifiers::CONTROL, 0),
        ('f', KeyModifiers::CONTROL, 10),
        ('b', KeyModifiers::NONE, 0),
        ('G', KeyModifiers::SHIFT, 31),
    ] {
        let event = Event::Key(KeyEvent::new(KeyCode::Char(character), modifiers));
        let action = view.action(event, None).unwrap();
        assert!(view.apply(&transcript, action).unwrap());
        view.draw_screen(&transcript, &mut out, (80, 12)).unwrap();
        assert_eq!(view.shown.start, expected, "{character} {modifiers:?}");
    }
}

#[test]
fn fullscreen_streaming_links_wait_for_the_destination_to_finish() {
    let live = Live::default();
    let mut scroll = FullscreenScroll {
        links: file_preview::Links {
            enabled: true,
            files: true,
            preview: true,
            ..file_preview::Links::default()
        },
        ..FullscreenScroll::default()
    };
    live.text(
        "[Guide](https://example.test/docs)\nRead src/lib.rs next.\nhttps://example.test/not-yet",
    );
    let frame = live.fullscreen_rows((80, 12), false, true, &mut scroll);
    let targets: Vec<_> = frame.rows.iter().flat_map(|row| &row.links).collect();
    assert_eq!(
        targets
            .iter()
            .filter_map(|hit| hit.target.web())
            .collect::<Vec<_>>(),
        ["https://example.test/docs"]
    );
    assert!(targets.iter().any(|hit| hit.target.preview().is_some()));

    live.text("-complete\n");
    let frame = live.fullscreen_rows((80, 12), false, true, &mut scroll);
    assert_eq!(
        frame
            .rows
            .iter()
            .flat_map(|row| &row.links)
            .filter_map(|hit| hit.target.web())
            .collect::<Vec<_>>(),
        [
            "https://example.test/docs",
            "https://example.test/not-yet-complete"
        ]
    );
}

#[test]
fn disabling_virtual_scroll_renders_every_section_for_the_same_window() {
    let rendered = std::cell::RefCell::new(HashSet::new());
    let rows = |section: usize, _: &HashSet<usize>| {
        rendered.borrow_mut().insert(section);
        vec![TranscriptRow::new(format!("message {section}"), None)]
    };
    let mut virtual_scroll = FullscreenScroll::default();
    let windowed = virtual_scroll.render(3, true, 50, 0..50, rows);
    assert_eq!(rendered.borrow().len(), 3);
    rendered.borrow_mut().clear();
    let mut every = FullscreenScroll {
        render_every_message: true,
        ..FullscreenScroll::default()
    };
    let full = every.render(3, true, 50, 0..50, rows);
    assert_eq!(rendered.borrow().len(), 50);
    assert_eq!(full.rows, windowed.rows);
    assert_eq!(full.rows[2].text, "message 49");
}

#[test]
fn fullscreen_keeps_the_paused_window_on_the_same_rows_when_output_grows() {
    let mut transcript = Transcript::default();
    for index in 0..12 {
        transcript.push(Kind::Reply, "Assistant", &format!("Reply {index:02}"));
    }
    let mut scroll = FullscreenScroll::default();
    transcript.fullscreen_rows((40, 5), false, true, &mut scroll);
    scroll.action = ScrollAction::Move(-8);
    let before = transcript.fullscreen_rows((40, 5), false, true, &mut scroll);
    transcript.partial = "Newly streamed text\n".repeat(10);
    let after = transcript.fullscreen_rows((40, 5), false, true, &mut scroll);
    assert_eq!(after.rows, before.rows);
    assert!(after.below);
    assert_eq!(after.new_messages, 1);

    transcript.append(
        &Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Final response".into())],
        },
        None,
        None,
    );
    let finished = transcript.fullscreen_rows((40, 5), false, true, &mut scroll);
    assert_eq!(finished.rows, before.rows);
    assert_eq!(finished.new_messages, 1);

    scroll.action = ScrollAction::End;
    let latest = transcript.fullscreen_rows((40, 5), false, true, &mut scroll);
    assert!(latest.rows.iter().any(|row| row.text == "Final response"));
    assert!(!latest.below);
    assert_eq!(latest.new_messages, 0);
}

#[test]
fn fullscreen_keeps_auto_follow_off_after_jumping_to_latest() {
    let mut transcript = Transcript::default();
    for index in 0..6 {
        transcript.push(Kind::Reply, "Assistant", &format!("Reply {index:02}"));
    }
    let mut scroll = FullscreenScroll::default();
    let before = transcript.fullscreen_rows((40, 5), false, false, &mut scroll);
    transcript.partial = "A new reply\n".repeat(8);
    let held = transcript.fullscreen_rows((40, 5), false, false, &mut scroll);
    assert_eq!(held.rows, before.rows);
    assert!(held.below);

    scroll.action = ScrollAction::End;
    let jumped = transcript.fullscreen_rows((40, 5), false, false, &mut scroll);
    assert_eq!(jumped.rows[0].text, "A new reply");
    transcript.partial.push_str(&"More text\n".repeat(8));
    let held_after_jump = transcript.fullscreen_rows((40, 5), false, false, &mut scroll);
    assert_eq!(held_after_jump.rows, jumped.rows);

    let enabled = transcript.fullscreen_rows((40, 5), false, true, &mut scroll);
    assert_eq!(enabled.rows[0].text, "More text");
    assert!(!enabled.below);
}

#[test]
fn fullscreen_peer_messages_disclose_only_when_the_preview_omits_text() {
    let mut transcript = Transcript::default();
    transcript.push_collapsible_message(Kind::PeerMessage, "Message from build", "完了");
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..FullscreenScroll::default()
    };
    let wide = transcript.fullscreen_rows((80, 8), false, true, &mut scroll);
    assert_eq!(wide.rows[0].text, "Message from build: 完了");
    assert_eq!(wide.rows[0].foreground, Some(Color::DarkGrey));
    assert!(wide.rows[0].disclosure.is_none());

    let narrow = transcript.fullscreen_rows((23, 8), false, true, &mut scroll);
    assert_eq!(narrow.rows[0].text, "Message from build: 完…");
    scroll.toggle_disclosure(0, narrow.positions[0]);
    let expanded = transcript.fullscreen_rows((23, 8), false, true, &mut scroll);
    assert_eq!(expanded.rows[1].text, "完了");
}

fn disclosed_rows(transcript: &Transcript, scroll: &mut FullscreenScroll) -> Vec<String> {
    scroll.action = ScrollAction::Start;
    transcript
        .fullscreen_rows((60, 80), false, true, scroll)
        .rows
        .into_iter()
        .map(|row| row.text)
        .collect()
}

#[test]
fn fullscreen_long_replies_stay_open_and_fold_to_a_preview_on_request() {
    let mut transcript = Transcript::default();
    let body = (1..=20)
        .map(|line| format!("Reply line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    transcript.append(
        &Message {
            role: Role::Assistant,
            blocks: vec![Block::Text(body), Block::Text("Short reply".into())],
        },
        None,
        None,
    );
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..FullscreenScroll::default()
    };
    let open = disclosed_rows(&transcript, &mut scroll);
    assert_eq!(open[0], "[−] Assistant");
    assert!(open.contains(&"Reply line 20".to_owned()), "{open:?}");
    assert!(open.contains(&"Assistant".to_owned()), "{open:?}");
    assert!(open.contains(&"Short reply".to_owned()), "{open:?}");

    scroll.action = ScrollAction::Start;
    let positions = transcript
        .fullscreen_rows((60, 80), false, true, &mut scroll)
        .positions;
    scroll.toggle_disclosure(0, positions[0]);
    let folded = disclosed_rows(&transcript, &mut scroll);
    assert_eq!(folded[0], "[+] Assistant");
    assert!(folded.contains(&"Reply line 8".to_owned()), "{folded:?}");
    assert!(!folded.contains(&"Reply line 9".to_owned()), "{folded:?}");
    assert!(folded.contains(&"… +12 lines".to_owned()), "{folded:?}");

    scroll.toggle_all_disclosures();
    assert_eq!(disclosed_rows(&transcript, &mut scroll), open);
}

#[test]
fn fullscreen_thinking_folds_to_its_heading_and_expands_on_request() {
    let mut transcript = Transcript::default();
    transcript.append(
        &Message {
            role: Role::Assistant,
            blocks: vec![
                Block::Opaque {
                    provider: noa_code_core::Provider::Anthropic,
                    raw: serde_json::json!({"type":"thinking","thinking":"First thought\nSecond thought"}),
                },
                Block::Text("Answer".into()),
            ],
        },
        None,
        None,
    );
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..FullscreenScroll::default()
    };
    let folded = disclosed_rows(&transcript, &mut scroll);
    assert_eq!(folded[0], "[+] Thinking · Assistant");
    assert_eq!(folded[1], "… +2 lines");
    assert!(!folded.contains(&"First thought".to_owned()), "{folded:?}");

    let positions = {
        scroll.action = ScrollAction::Start;
        transcript
            .fullscreen_rows((60, 80), false, true, &mut scroll)
            .positions
    };
    scroll.toggle_disclosure(0, positions[0]);
    let expanded = disclosed_rows(&transcript, &mut scroll);
    assert_eq!(expanded[0], "[−] Thinking · Assistant");
    assert_eq!(expanded[1], "First thought");
    assert_eq!(expanded[2], "Second thought");
}

#[test]
fn a_reply_after_tools_continues_the_turn_without_repeating_its_heading() {
    let mut transcript = Transcript::default();
    let input = serde_json::json!({"path": "src/main.rs"});
    transcript.push(Kind::Prompt, "You", "Check it");
    transcript.push(Kind::Reply, "Assistant · model", "Reading first.");
    transcript.push_tool_call(Role::Assistant, ("a", "read", &input), "Assistant");
    transcript.push_tool_result(0, "a", "one", &[], false);
    transcript.push(Kind::Reply, "Assistant · model", "All good.");
    transcript.push(Kind::Prompt, "You", "Again");
    transcript.push(Kind::Reply, "Assistant · model", "Still good.");
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..FullscreenScroll::default()
    };
    let rows = disclosed_rows(&transcript, &mut scroll);
    let headings = rows
        .iter()
        .filter(|row| *row == "Assistant · model")
        .count();
    assert_eq!(headings, 2, "{rows:?}");
    assert!(rows.contains(&"All good.".to_owned()), "{rows:?}");
}

#[test]
fn reports_hang_wrapped_values_and_keep_long_paths_copyable() {
    let path = "/a/very/long/path/without/spaces.jsonl";
    let report = format!("Usage: 12 input, 34 output\n{path}");
    let mut scroll = FullscreenScroll::default();
    let frame = Transcript::report(&report).fullscreen_rows((21, 20), false, true, &mut scroll);
    let rows: Vec<_> = frame.rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(rows[..2], ["Usage: 12 input, 34", "       output"]);
    assert_eq!(rows[2..].concat(), path);
}

#[test]
fn the_jump_label_names_only_a_key_that_works() {
    let mut frame = crate::tui::transcript::fullscreen::FullscreenRows {
        below: true,
        new_messages: 1,
        ..Default::default()
    };
    assert_eq!(
        frame.jump_label(80, Some("Ctrl+B")).as_deref(),
        Some("Jump to bottom · 1 new message · Ctrl+B")
    );
    frame.new_messages = 0;
    assert_eq!(
        frame.jump_label(80, None).as_deref(),
        Some("Jump to bottom")
    );
    frame.below = false;
    assert_eq!(frame.jump_label(80, None), None);
}
