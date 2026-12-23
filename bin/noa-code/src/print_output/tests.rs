use std::path::Path;

use noa_code_core::{Block, Image, Message, Provider, Role, StopReason, ToolResultPart};

use super::*;
use crate::managed_sessions::parse_session_id;
use crate::wall_clock::TimeFormat;

#[test]
fn full_peer_messages_are_included_in_background_output_only() {
    let peer_text = "Build ready.\nSecond line of the update.";
    for background in [false, true] {
        let mut bytes = Vec::new();
        let mut output = Output::new(
            &mut bytes,
            Format::StreamJson,
            true,
            false,
            "session".into(),
        );
        if background {
            output.enable_background_events(TimeFormat::default());
        }
        output.peer_message("builder", peer_text);
        let event = serde_json::Deserializer::from_slice(&bytes)
            .into_iter::<Value>()
            .map(Result::unwrap)
            .find(|event| event["subtype"] == "peer_notification")
            .unwrap();
        assert_eq!(event["content"], "Message from builder: Build ready.");
        let payload = background.then(|| json!({"sender":"builder","text":peer_text}));
        assert_eq!(event.get("peer_message"), payload.as_ref());
    }
}

#[test]
fn message_display_only_replaces_text_in_the_assistant_frame() {
    let mut bytes = Vec::new();
    let mut output = Output::new(
        &mut bytes,
        Format::StreamJson,
        true,
        false,
        "session".into(),
    );
    let thinking = json!({"type":"thinking","thinking":"fixture","signature":"fixture-signature"});
    let message = Message {
        role: Role::Assistant,
        blocks: vec![
            Block::Opaque {
                provider: Provider::Anthropic,
                raw: thinking.clone(),
            },
            Block::Text("one".into()),
            Block::ToolCall {
                id: "read-1".into(),
                name: "read".into(),
                input: json!({"path":"fixture.txt"}),
            },
            Block::Text("two".into()),
        ],
    };
    output.message(&message, Some(&StopReason::ToolUse), Some("visible"));
    output.message(&message, Some(&StopReason::ToolUse), Some(""));
    let events: Vec<Value> = serde_json::Deserializer::from_slice(&bytes)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let call =
        json!({"type":"tool_use","id":"read-1","name":"Read","input":{"path":"fixture.txt"}});
    assert_eq!(
        events[0]["message"]["content"],
        json!([
            thinking, {"type":"text","text":"visible"}, call
        ])
    );
    assert_eq!(events[1]["message"]["content"], json!([thinking, call]));
    assert_eq!(noa_code_agent::response_text(&message.blocks), "onetwo");
}

#[test]
fn sdk_search_tool_names_match_in_init_and_assistant_messages() {
    let mut bytes = Vec::new();
    let mut output = Output::new(
        &mut bytes,
        Format::StreamJson,
        true,
        false,
        "session".into(),
    );
    output.init(
        Path::new("/project"),
        "model",
        "default",
        vec!["grep".into(), "glob".into()],
        false,
        &[],
    );
    let input = json!({"pattern": "example", "output_mode": "count"});
    output.message(
        &Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "search".into(),
                name: "grep".into(),
                input: input.clone(),
            }],
        },
        Some(&StopReason::ToolUse),
        None,
    );
    let mut events = serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>();
    assert_eq!(
        events.next().unwrap().unwrap()["tools"],
        json!(["Grep", "Glob"])
    );
    let call = &events.next().unwrap().unwrap()["message"]["content"][0];
    assert_eq!(call["name"], "Grep");
    assert_eq!(call["input"], input);
}

#[test]
fn local_clear_reports_the_new_session_without_model_usage() {
    let id = "550e8400-e29b-41d4-a716-446655440000";
    let mut bytes = Vec::new();
    let mut output = Output::new(&mut bytes, Format::StreamJson, true, false, id.into());
    output.begin_clear_conversation().unwrap();
    output.finish_local("", Some("clear")).unwrap();
    let mut events = serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>();
    let reset = events.next().unwrap().unwrap();
    let tasks = events.next().unwrap().unwrap();
    let result = events.next().unwrap().unwrap();
    assert!(events.next().is_none());
    assert_eq!(reset["type"], "conversation_reset");
    assert_eq!(reset["session_id"], id);
    assert_eq!(reset["new_conversation_id"], reset["uuid"]);
    assert_eq!(reset["user_message_uuid"], result["user_message_uuid"]);
    assert_ne!(reset["new_conversation_id"], result["session_id"]);
    assert_eq!(tasks["subtype"], "background_tasks_changed");
    assert_eq!(tasks["session_id"], id);
    assert_ne!(result["session_id"], id);
    assert_eq!(result["type"], "result");
    assert_eq!(result["local_command"], "clear");
    assert_eq!(result["num_turns"], 0);
    assert_eq!(result["result"], "");
    assert!(result["stop_reason"].is_null());
}

#[test]
fn stream_writes_tool_messages_and_reports_usage_across_model_requests() {
    let id = "550e8400-e29b-41d4-a716-446655440000";
    let mut bytes = Vec::new();
    let mut output = Output::new(&mut bytes, Format::StreamJson, true, false, id.into());
    output.init(
        Path::new("/project"),
        "model",
        "default",
        vec!["read".into()],
        false,
        &[],
    );
    output.request();
    output.attempt(Duration::from_millis(42));
    output.usage(&TokenUsage {
        input_tokens: Some(3),
        output_tokens: Some(5),
        inference_geo: Some(noa_code_core::InferenceGeo::Us),
        ..TokenUsage::default()
    });
    output.message(
        &Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "tool_1".into(),
                name: "read".into(),
                input: json!({ "path": "README.md" }),
            }],
        },
        Some(&StopReason::ToolUse),
        None,
    );
    output.message(
        &Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "tool_1".into(),
                content: "Read result".into(),
                parts: Vec::new(),
                is_error: false,
            }],
        },
        None,
        None,
    );
    output.request();
    output.attempt(Duration::from_millis(6));
    output.usage(&TokenUsage {
        output_tokens: Some(2),
        cache_read_input_tokens: Some(4),
        inference_geo: Some(noa_code_core::InferenceGeo::Global),
        ..TokenUsage::default()
    });
    output.finish(&StopReason::EndTurn, "Done.").unwrap();

    let mut lines = serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>();
    let init = lines.next().unwrap().unwrap();
    let assistant = lines.next().unwrap().unwrap();
    let user = lines.next().unwrap().unwrap();
    let result = lines.next().unwrap().unwrap();
    assert!(lines.next().is_none());
    assert_eq!(init["subtype"], "init");
    assert_eq!(assistant["message"]["stop_reason"], "tool_use");
    assert_eq!(assistant["message"]["usage"]["inference_geo"], "us");
    assert_eq!(assistant["message"]["content"][0]["id"], "tool_1");
    assert_eq!(user["message"]["content"][0]["tool_use_id"], "tool_1");
    assert_eq!(result["duration_api_ms"], 48);
    assert_eq!(result["num_turns"], 2);
    assert_eq!(result["usage"]["input_tokens"], 3);
    assert_eq!(result["usage"]["output_tokens"], 7);
    assert_eq!(result["usage"]["cache_read_input_tokens"], 4);
    assert!(result["usage"].get("inference_geo").is_none());
    for event in [init, assistant, user, result] {
        assert_eq!(event["session_id"], id);
        assert!(parse_session_id(event["uuid"].as_str().unwrap()).is_ok());
    }
}

#[test]
fn stream_keeps_read_image_content_and_sdk_data_under_the_same_tool_call() {
    let mut bytes = Vec::new();
    let mut output = Output::new(
        &mut bytes,
        Format::StreamJson,
        true,
        false,
        "fixture".into(),
    );
    let data = "iVBORw0KGgo=";
    let response = json!({"type":"image","file":{
        "type":"image/png","base64":data,"originalSize":8
    }});
    output.record_tool_response("image-call", response.clone());
    output.message(
        &Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "image-call".into(),
                content: String::new(),
                parts: vec![ToolResultPart::Image(
                    Image::from_base64("image/png", data).unwrap(),
                )],
                is_error: false,
            }],
        },
        None,
        None,
    );
    let event: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(event["tool_use_result"], response);
    assert_eq!(
        event["message"]["content"],
        json!([
            {"type":"tool_result","tool_use_id":"image-call","is_error":false,"content":[
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":data}}
            ]}
        ])
    );
}

#[test]
fn stream_emits_the_pdf_document_and_its_sdk_payload_for_the_same_read() {
    let mut bytes = Vec::new();
    let mut stream = Output::new(
        &mut bytes,
        Format::StreamJson,
        true,
        false,
        "fixture".into(),
    );
    let data = "JVBERi0xLjQK";
    let sdk_result = json!({"type":"pdf","file":{
        "filePath":"/project/fixture.pdf","base64":data,"originalSize":9
    }});
    stream.record_tool_response("pdf-call", sdk_result.clone());
    stream.message(
        &Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "pdf-call".into(),
                content: "PDF read".into(),
                parts: vec![ToolResultPart::Pdf(
                    noa_code_core::Pdf::from_base64("fixture.pdf".into(), data).unwrap(),
                )],
                is_error: false,
            }],
        },
        None,
        None,
    );
    let event: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(event["tool_use_result"], sdk_result);
    let block = &event["message"]["content"][0];
    assert_eq!(block["tool_use_id"], "pdf-call");
    assert_eq!(block["content"][1]["type"], "document");
    assert_eq!(block["content"][1]["source"]["data"], data);
}

#[test]
fn unchecked_auto_mode_denial_sets_is_error_unless_disabled() {
    let run = |disabled: bool, kind: &str| {
        let mut bytes = Vec::new();
        let mut output = Output::new(
            &mut bytes,
            Format::StreamJson,
            true,
            false,
            "fixture".into(),
        )
        .with_permission_denials(true);
        output.disable_unchecked_actions_error = disabled;
        output.event(json!({
            "type": "system",
            "subtype": "permission_denied",
            "tool_name": "Bash",
            "tool_use_id": "call-1",
            "tool_input": {"command": "echo hi"},
            "auto_mode_unchecked": kind,
        }));
        let no_check = output.has_unchecked_no_check_in_session();
        output.finish(&StopReason::EndTurn, "done").unwrap();
        let lines: Vec<Value> = String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let result = lines
            .into_iter()
            .find(|v| v["type"] == "result")
            .expect("result frame");
        (result, no_check)
    };

    let (errored, no_check) = run(false, "no_verdict");
    assert_eq!(errored["subtype"], "success");
    assert_eq!(errored["is_error"], true);
    assert_eq!(
        errored["permission_denials"][0]["auto_mode_unchecked"],
        "no_verdict"
    );
    assert!(!no_check);

    let (suppressed, no_check_session) = run(true, "no_check_in_session");
    assert_eq!(suppressed["subtype"], "success");
    assert_eq!(suppressed["is_error"], false);
    assert!(no_check_session);
}

#[test]
fn session_state_events_and_startup_failure_results_match_schema() {
    let mut enabled_bytes = Vec::new();
    let mut enabled = Output::new(
        &mut enabled_bytes,
        Format::StreamJson,
        true,
        false,
        "sess-state".into(),
    )
    .with_session_state_events(true);
    enabled.emit_session_state(SessionState::Running);
    enabled.emit_session_state(SessionState::RequiresAction);
    enabled.emit_session_state(SessionState::Idle);
    let frames: Vec<Value> = String::from_utf8(enabled_bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let states: Vec<&str> = frames
        .iter()
        .filter(|frame| frame["subtype"] == "session_state_changed")
        .map(|frame| frame["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, vec!["running", "requires_action", "idle"]);

    let mut disabled_bytes = Vec::new();
    let mut disabled = Output::new(
        &mut disabled_bytes,
        Format::StreamJson,
        true,
        false,
        "sess-state".into(),
    );
    disabled.emit_session_state(SessionState::Running);
    assert!(disabled_bytes.is_empty());

    let mut startup_bytes = Vec::new();
    write_startup_failure_result(
        &mut startup_bytes,
        "cli_version_too_old",
        "version too old",
        "sess-fail",
    )
    .unwrap();
    let result: Value = serde_json::from_slice(&startup_bytes).unwrap();
    assert_eq!(result["type"], "result");
    assert_eq!(result["subtype"], "error_during_execution");
    assert_eq!(result["is_error"], true);
    assert_eq!(result["startup_failure_reason"], "cli_version_too_old");
    assert_eq!(result["errors"], json!(["version too old"]));
    assert_eq!(result["session_id"], "sess-fail");
}
