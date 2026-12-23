use std::fs::OpenOptions;
use std::io::{self, Write};

use noa_code_core::{Block, Image, Message, Pdf, Role, StopReason, ToolResultPart};
use serde_json::json;

use super::config;
use crate::session::*;

#[test]
fn image_payloads_round_trip_through_saved_message_records() {
    let message = Message {
        role: Role::User,
        blocks: vec![Block::Image(
            Image::from_base64("image/png", "iVBORw0KGgo=").unwrap(),
        )],
    };
    let record = encode_message(&message);
    assert_eq!(decode_message(record.clone()).unwrap(), message);
    let mut corrupt = record;
    corrupt["blocks"][0]["data"] = json!("image://not-base64");
    assert!(decode_message(corrupt).is_err());
}

#[test]
fn a_top_level_pdf_round_trips_as_user_input() {
    let pdf = Pdf::from_base64("fixture.pdf".into(), "JVBERi0xLjQK").unwrap();
    let message = Message {
        role: Role::User,
        blocks: vec![Block::Pdf(pdf)],
    };
    assert!(message.has_user_input());
    assert_eq!(decode_message(encode_message(&message)).unwrap(), message);
}

#[test]
fn tool_result_parts_round_trip_and_legacy_image_results_still_open() {
    let image = Image::from_base64("image/png", "iVBORw0KGgo=").unwrap();
    let document = Pdf::from_base64("fixture.pdf".into(), "JVBERi0xLjQK").unwrap();
    let message = Message {
        role: Role::User,
        blocks: vec![Block::ToolResult {
            call_id: "read".into(),
            content: "Read result".into(),
            parts: vec![
                ToolResultPart::Pdf(document),
                ToolResultPart::Image(image.clone()),
                ToolResultPart::Text("Page 3 was unavailable.".into()),
            ],
            is_error: false,
        }],
    };
    assert_eq!(decode_message(encode_message(&message)).unwrap(), message);
    let legacy = json!({"role":"user","blocks":[{
        "type":"result","call_id":"read","content":"","error":false,
        "images":[{"type":"image","media_type":"image/png","data":"iVBORw0KGgo="}],
    }]});
    assert_eq!(
        decode_message(legacy).unwrap().blocks,
        [Block::ToolResult {
            call_id: "read".into(),
            content: String::new(),
            parts: vec![ToolResultPart::Image(image)],
            is_error: false,
        }]
    );
}

#[test]
fn review_tree_metadata_only_accepts_full_object_ids() {
    for tree in ["f".repeat(40), "a".repeat(64)] {
        let value = json!({"tree":tree,"untracked":[]});
        assert_eq!(ReviewBaseline::decode(value).unwrap().tree, tree);
    }
    for tree in ["HEAD", "--stat", &"z".repeat(40)] {
        let value = json!({"tree":tree,"untracked":[]});
        assert!(ReviewBaseline::decode(value).is_err(), "{tree}");
    }
}

#[test]
fn malformed_records_are_rejected_as_invalid_data() {
    let dir = tempfile::tempdir().unwrap();
    let records = [
        "[1]",
        "\"message\"",
        "5",
        "null",
        "{}",
        "{\"message\":[]}",
        "{\"message\":{\"role\":\"user\"}}",
        "{\"message\":{\"role\":\"user\",\"blocks\":[1]}}",
        "{\"message\":{\"role\":\"user\",\"blocks\":[{\"type\":\"text\",\"text\":1}]}}",
        "{\"message\":{\"role\":\"user\",\"blocks\":[{\"type\":\"call\",\"id\":\"c\"}]}}",
        "{\"rejected_completion\":{\"reason\":\"review failed\",\"report\":\"details\"}}",
    ];
    for (index, record) in records.into_iter().enumerate() {
        let path = dir.path().join(format!("bad-{index}.jsonl"));
        drop(Session::create(&path, config(dir.path())).unwrap());
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(format!("{record}\n").as_bytes())
            .unwrap();
        let error = Session::read(&path).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{record}");
    }
}

#[test]
fn every_stop_reason_round_trips() {
    for stop in [
        StopReason::Interrupted,
        StopReason::EndTurn,
        StopReason::ToolUse,
        StopReason::Continue,
        StopReason::MaxTokens,
        StopReason::Refusal(None),
        StopReason::ContextExceeded,
        StopReason::Failed("HTTP 529".into()),
        StopReason::Other("stopped after 3 turns".into()),
    ] {
        assert_eq!(decode_stop(&encode_stop(&stop)).unwrap(), Some(stop));
    }
}
