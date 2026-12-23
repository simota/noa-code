use super::super::Live;
use super::super::section::Kind;
use noa_code_core::{Block, Message, Role};

fn result(id: &str, content: &str) -> Message {
    Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: id.into(),
            content: content.into(),
            parts: Vec::new(),
            is_error: false,
        }],
    }
}

fn call(id: &str) -> Block {
    Block::ToolCall {
        id: id.into(),
        name: "read".into(),
        input: serde_json::json!({"path": "src/main.rs"}),
    }
}

#[test]
fn a_dialog_shows_what_led_to_it_and_the_turn_end_prints_only_the_rest() {
    let live = Live::subagent();
    let assistant = |blocks| Message {
        role: Role::Assistant,
        blocks,
    };
    live.message(&assistant(vec![Block::Text("Reading.".into()), call("a")]));
    live.message(&result("a", "one"));
    live.message(&assistant(vec![Block::Text("Editing.".into()), call("b")]));
    let kinds = |closing| -> Vec<(bool, String)> {
        live.take_unseen(closing)
            .into_iter()
            .map(|section| (section.kind == Kind::Reply, section.body))
            .collect()
    };
    assert_eq!(
        kinds(false),
        [
            (true, "Reading.".to_owned()),
            (false, "one".to_owned()),
            (true, "Editing.".to_owned())
        ]
    );
    assert!(kinds(false).is_empty());
    live.message(&result("b", "two"));
    assert_eq!(kinds(true), [(false, "two".to_owned())]);
}
