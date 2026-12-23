use crate::tui::transcript::Transcript;
use crate::tui::transcript::live::Live;
use crate::tui::transcript::section::Kind;
use crate::{peer_messaging, sessions};
use noa_code_agent::{ReplyMetadata, TaskInput};
use noa_code_core::{Block, Message, Provider, Role};

use serde_json::json;

#[test]
fn transcript_describes_the_ide_attachment_without_rendering_its_text() {
    let mut transcript = Transcript::default();
    let message = Message {
        role: Role::User,
        blocks: vec![
            Block::Text("Review this".into()),
            Block::ModelContext(concat!(
                "<ide_context>\n",
                r#"{"path":"src/lib.rs","start_line":4,"end_line":6,"selected_text":"editor buffer"}"#,
                "\n</ide_context>"
            ).into()),
            Block::ModelContext("unrelated runtime context".into()),
        ],
    };
    transcript.append(&message, None, None);
    let rendered = transcript.plain_text();
    assert!(rendered.contains("You\nReview this\n"));
    assert!(rendered.contains("IDE\nSelected 3 lines from src/lib.rs\n"));
    assert!(!rendered.contains("editor buffer"));
    assert!(!rendered.contains("unrelated runtime context"));
}

#[test]
fn transcript_preserves_the_full_peer_message_under_the_sender_name() {
    let mut transcript = Transcript::default();
    let message = Message {
        role: Role::User,
        blocks: vec![Block::ModelContext(
            concat!(
                "<cross-session-message sender=\"build &amp; test\" address=\"worker\">\n",
                "First line\n/exit &lt;tag&gt; &amp;quot;literal&amp;quot;",
                "\n</cross-session-message>"
            )
            .into(),
        )],
    };
    transcript.append(&message, None, None);
    assert_eq!(transcript.sections.len(), 1);
    let section = &transcript.sections[0];
    assert!(section.kind == Kind::PeerMessage);
    assert_eq!(section.title, "Message from build & test");
    assert_eq!(section.body, "First line\n/exit <tag> &quot;literal&quot;");
    assert_eq!(section.disclosure, Some(0));
    assert!(transcript.prompt_sections.is_empty());
}

#[test]
fn delivery_failure_is_a_peer_notice_without_a_synthetic_prompt() {
    let blocks = vec![Block::ModelContext(format!(
        "{}\nPeer message to worker was dropped because its inbox was full.\nDo not resend these messages immediately.\n</peer-delivery-failure>",
        peer_messaging::DELIVERY_FAILURE_PREFIX,
    ))];
    let task = crate::tui::Task::from_channel(blocks.clone());
    let live = Live::new(&sessions::ConversationState::new(None), Some(&task));
    assert!(live.0.lock().unwrap().next_task.is_none());
    live.message(&Message {
        role: Role::User,
        blocks,
    });
    let transcript = live.0.lock().unwrap();
    assert_eq!(transcript.sections.len(), 1);
    assert_eq!(transcript.sections[0].title, "Peer");
    assert_eq!(
        transcript.sections[0].body,
        "Peer message to worker was dropped because its inbox was full."
    );
    assert!(transcript.prompt_sections.is_empty());
}

#[test]
fn transcript_shows_only_visible_reasoning_and_attaches_metadata_to_its_reply() {
    let input = TaskInput {
        text: "actual prompt".into(),
        findings: None,
        handoff: None,
        checkpoint: None,
        message_uuid: None,
        turn_effort: None,
        invoked_skills: Vec::new(),
    };
    let user = Message {
        role: Role::User,
        blocks: vec![Block::Text("internal context".into())],
    };
    let assistant = Message {
        role: Role::Assistant,
        blocks: vec![
            Block::Opaque {
                provider: Provider::Anthropic,
                raw: json!({"type":"thinking", "thinking":"model summary\u{1b}[2J", "signature":"raw signature"}),
            },
            Block::Opaque {
                provider: Provider::Anthropic,
                raw: json!({"type":"redacted_thinking", "data":"redacted data"}),
            },
            Block::Opaque {
                provider: Provider::OpenAi,
                raw: json!({"type":"reasoning", "summary":[{"type":"summary_text", "text":"second summary"}], "encrypted_content":"ciphertext"}),
            },
            Block::Text("answer".into()),
        ],
    };
    let transcript = Transcript::from_messages(
        &[user, assistant],
        &[Some(input)],
        &[ReplyMetadata {
            model: Some("model-id".into()),
            unix_seconds: Some(3661),
        }],
        &[],
        &[],
        Default::default(),
    )
    .with_time_format(crate::wall_clock::TimeFormat::Utc);
    let display = transcript.plain_text();
    assert!(display.contains("You\nactual prompt"));
    assert!(display.contains("Thinking · Assistant · model-id · 01:01Z\nmodel summary[2J"));
    assert!(display.contains("The provider did not return a visible summary."));
    assert!(display.contains("second summary"));
    assert!(display.contains("Assistant · model-id · 01:01Z\nanswer"));
    for opaque in [
        "internal context",
        "raw signature",
        "redacted data",
        "ciphertext",
        "\u{1b}",
    ] {
        assert!(!display.contains(opaque), "{opaque:?}");
    }
}
