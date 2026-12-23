use crate::tui::transcript::Transcript;
use crate::tui::transcript::fullscreen::FullscreenScroll;
use crate::tui::transcript::live::Live;
use crate::tui::transcript::notices::{Notices, Tone};
use crate::tui::transcript::section::Kind;
use noa_code_core::{Block, Message, Role};

fn message(role: Role, text: &str) -> Message {
    Message {
        role,
        blocks: vec![Block::Text(text.to_owned())],
    }
}

fn titles(transcript: &Transcript) -> Vec<&str> {
    transcript
        .sections
        .iter()
        .map(|section| section.title.as_str())
        .collect()
}

fn saved(history: &[Message], notices: &Notices) -> Transcript {
    Transcript::with_notices(history, &[], &[], &[], &[], Default::default(), notices)
}

#[test]
fn notices_keep_their_place_between_turns_and_follow_a_rewind() {
    let notices = Notices::default();
    let mut history = vec![
        message(Role::User, "First"),
        message(Role::Assistant, "Done"),
    ];
    notices.push("/copy", "Copied", Tone::Info);
    assert_eq!(
        titles(&saved(&history, &notices)),
        ["You", "Assistant", "/copy"]
    );
    history.extend([
        message(Role::User, "Second"),
        message(Role::Assistant, "Done again"),
    ]);
    notices.push("Failed", "Offline", Tone::Failure);
    assert_eq!(
        titles(&saved(&history, &notices)),
        ["You", "Assistant", "/copy", "You", "Assistant", "Failed"]
    );
    notices.truncate(2);
    assert_eq!(
        titles(&saved(&history[..2], &notices)),
        ["You", "Assistant", "/copy"]
    );
}

#[test]
fn a_completed_turn_keeps_its_duration_until_a_rewind_without_adding_rows() {
    let live = Live::default();
    live.message(&message(Role::User, "Explain"));
    live.turn_completed(Some("3s elapsed · done 10:42"));
    let transcript = live.0.lock().unwrap().clone();
    assert_eq!(titles(&transcript), ["You"]);
    assert_eq!(
        transcript.notices.completed().as_deref(),
        Some("3s elapsed · done 10:42")
    );
    transcript.notices.truncate(0);
    assert!(transcript.notices.completed().is_none());
}

#[test]
fn an_interrupted_reply_stays_above_the_reason_it_stopped() {
    let live = Live::default();
    live.message(&message(Role::User, "Explain"));
    live.text("The first half of the answer");
    live.keep_unfinished_reply();
    live.closing_notice("Interrupted", "Turn interrupted.", Tone::Failure);
    let transcript = live.0.lock().unwrap().clone();
    assert_eq!(
        titles(&transcript),
        ["You", "Assistant · unfinished", "Interrupted"]
    );
    let rebuilt = saved(&[message(Role::User, "Explain")], &transcript.notices);
    assert_eq!(titles(&rebuilt), titles(&transcript));
    assert!(rebuilt.sections[1].kind == Kind::Reply);
    let outcome = rebuilt.focus_content();
    let rows = outcome.rows(60);
    assert!(rows.last().unwrap().text.contains("Turn interrupted."));
}

#[test]
fn parallel_results_replace_their_own_calls_and_leave_a_gap_before_the_reply() {
    let mut transcript = Transcript::default();
    for (id, path) in [("a", "one.rs"), ("b", "two.rs"), ("c", "three.rs")] {
        let input = serde_json::json!({ "path": path });
        transcript.push_tool_call(Role::Assistant, (id, "read", &input), "Assistant");
    }
    transcript.push_tool_result(0, "a", "1", &[], false);
    transcript.push_tool_result(1, "b", "two.rs: missing file", &[], true);
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..Default::default()
    };
    let mut rows = |transcript: &Transcript| -> Vec<String> {
        transcript
            .fullscreen_rows((60, 20), false, true, &mut scroll)
            .rows
            .into_iter()
            .map(|row| row.text)
            .collect()
    };
    assert_eq!(
        rows(&transcript),
        [
            "[+] ✓ read  one.rs · 1 line",
            "[+] read  two.rs",
            "[+] ✗ read  two.rs · missing file",
            "[+] read  three.rs",
        ]
    );
    transcript.push_tool_result(2, "c", "1\n2", &[], false);
    transcript.push(Kind::Reply, "Assistant", "Finished");
    assert_eq!(
        rows(&transcript)[3..],
        [
            "[+] ✓ read  three.rs · 2 lines",
            "",
            "Assistant",
            "Finished",
            ""
        ]
    );
}

#[test]
fn question_calls_show_the_topics_and_the_answers_instead_of_the_request() {
    let mut transcript = Transcript::default();
    let input = serde_json::json!({"questions":[
        {"question":"Which store?","header":"Storage","options":[]},
        {"question":"Which checks?","header":"Checks","options":[]}
    ]});
    transcript.push_tool_call(
        Role::Assistant,
        ("q", "AskUserQuestion", &input),
        "Assistant",
    );
    transcript.push_tool_result(
        0,
        "q",
        "User answers\n- Which store? Redis\n- Which checks? Clippy",
        &[],
        false,
    );
    let mut scroll = FullscreenScroll {
        disclosure_enabled: true,
        ..Default::default()
    };
    let rows = transcript
        .fullscreen_rows((60, 20), false, true, &mut scroll)
        .rows;
    let text: Vec<_> = rows.iter().map(|row| row.text.as_str()).collect();
    assert_eq!(
        text,
        [
            "[+] AskUserQuestion  Storage · Checks",
            "Your answers",
            "- Which store? Redis",
            "- Which checks? Clippy",
            "",
        ]
    );
}
