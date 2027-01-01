use super::*;
use crate::tui::RecallLimit;

#[tokio::test]
async fn stream_accepts_text_and_blocks_after_handling_control_requests() {
    let bytes = br#"
{"type":"keep_alive"}
{"type":"control_request","request_id":"ready","request":{"subtype":"initialize","hooks":null}}
{"type":"control_request","request_id":"completion","request":{"subtype":"initialize","hooks":{"Stop":[{"hookCallbackIds":["main"]}],"SubagentStop":[{"matcher":"reader","hookCallbackIds":["child"]}]}}}
{"type":"control_request","request_id":"lifecycle","request":{"subtype":"initialize","hooks":{"StopFailure":[{"matcher":"rate_limit","hookCallbackIds":["failure"]}],"SubagentStart":[{"matcher":"reader","hookCallbackIds":["start"]}],"UserPromptSubmit":[{"hookCallbackIds":["check"]}]}}}
{"type":"control_request","request_id":"future","request":{"subtype":"initialize","hooks":{"UnknownEvent":[{"hookCallbackIds":["future"],"onFailure":"custom"}]}}}
{"type":"user","message":{"role":"user","content":"first"},"session_id":"default"}
{"type":"control_request","request_id":"mixed","request":{"subtype":"initialize","hooks":{"UnknownEvent":[{"hookCallbackIds":["future"]}],"UserPromptSubmit":[{"hookCallbackIds":["check"]}]}}}
{"type":"control_request","request_id":"invalid","request":{"subtype":"initialize","hooks":{"UnknownEvent":[{"hookCallbackIds":[42]}]}}}
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"second"},{"type":"text","text":"part"}]}}"#;
    let mut stream = Stream::spawn(&bytes[..], true, false).unwrap();
    let mut output = Vec::new();
    assert_eq!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .unwrap()
            .text,
        "first"
    );
    assert!(!stream.hooks().has_prompt());
    assert_eq!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .unwrap()
            .text,
        "second\n\npart"
    );
    assert!(stream.hooks().has_prompt());
    assert!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
    let mut responses = serde_json::Deserializer::from_slice(&output).into_iter::<Value>();
    assert_eq!(
        responses.next().unwrap().unwrap()["response"]["subtype"],
        "success"
    );
    let completion = responses.next().unwrap().unwrap();
    assert_eq!(completion["response"]["request_id"], "completion");
    assert_eq!(completion["response"]["response"]["hooks_applied"], true);
    let lifecycle = responses.next().unwrap().unwrap();
    assert_eq!(lifecycle["response"]["request_id"], "lifecycle");
    assert_eq!(lifecycle["response"]["response"]["hooks_applied"], true);
    for id in ["future", "mixed"] {
        let frame = responses.next().unwrap().unwrap();
        assert_eq!(frame["response"]["request_id"], id);
        assert_eq!(frame["response"]["subtype"], "success");
        assert_eq!(frame["response"]["response"]["hooks_applied"], true);
    }
    let invalid = responses.next().unwrap().unwrap();
    assert_eq!(
        invalid["response"],
        json!({
            "subtype":"error",
            "request_id":"invalid",
            "error":"initialize: hooks must map hook events to arrays of matchers carrying hookCallbackIds arrays and string matchers"
        })
    );
}
#[tokio::test]
async fn stream_rejects_unsupported_blocks_and_oversized_frames() {
    let invalid = br#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://example.invalid/image.png"}}]}}"#;
    let invalid_mime = br#"{"type":"user","message":{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/svg+xml","data":"dGVzdA=="}}]}}"#;
    let oversized = vec![b'a'; MAX_FRAME_BYTES + 1];
    for (bytes, reason) in [
        (invalid.to_vec(), "image source must be inline base64"),
        (invalid_mime.to_vec(), "unsupported image MIME type"),
        (oversized, "frame exceeds 10 MiB"),
    ] {
        let mut stream = Stream::spawn(io::Cursor::new(bytes), false, false).unwrap();
        let error = stream
            .next_turn(&mut io::sink(), no_session_control)
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(
            error
                .to_string()
                .starts_with("stream-json input on line 1:")
        );
        assert!(error.to_string().contains(reason));
    }
}

#[tokio::test]
async fn clipboard_recall_returns_a_bounded_reference_to_the_original_frame() {
    let frame = json!({
        "type":"user",
        "message":{"role":"user","content":[
            {"type":"text","text":"界 "},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"YQ=="}},
            {"type":"text","text":" after"}
        ]},
        "noa_clipboard":{"text":"界 [Image #1] after","ranges":[[2,12]]}
    });
    let separate_image = json!({"type":"user","message":frame["message"]});
    let earlier = json!({"type":"user","message":{"role":"user","content":"First"}});
    let wire = format!("{earlier}\n\n{frame}\n{separate_image}\n");
    let directory = noa_code_tools::tempdir().unwrap();
    let path = directory.path().join("input");
    std::fs::write(&path, &wire).unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    let mut stream = Stream::spawn(io::Cursor::new(wire), false, false)
        .unwrap()
        .with_background_approvals(Some(&path));
    stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap();
    let input = stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap();
    let (task, (uuid, content)) = input.into_task();
    assert_eq!(task.text, "界 [Image #1] after");
    stream.queue_read_input(task, uuid, content);

    let mut output = Vec::new();
    stream
        .recall_queued_input(&mut output, "old-client", true, false, RecallLimit::new(0))
        .unwrap();
    let control: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(control["response"]["response"]["recalled"], json!([]));
    output.clear();
    stream
        .recall_queued_input(&mut output, "new-client", true, true, RecallLimit::new(0))
        .unwrap();
    let control: Value = serde_json::from_slice(&output).unwrap();
    let entries = control["response"]["response"]["recalled"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 1);
    let reference = &entries[0];
    assert_eq!(reference["inputOffset"], earlier.to_string().len() + 2);
    assert_eq!(reference["inputLength"], frame.to_string().len() + 1);
    assert!(reference.get("content").is_none());
    let recalled = read_recalled_clipboard(&file, reference).unwrap();
    assert_eq!(recalled.text, "界 [Image #1] after");
    assert_eq!(recalled.stream_content(), frame["message"]["content"]);
    assert_eq!(std::io::Seek::stream_position(&mut file).unwrap(), 0);
    assert!(read_recalled_clipboard(&file, &json!({"inputOffset":0,"inputLength":1})).is_err());
    assert!(
        read_recalled_clipboard(
            &file,
            &json!({"inputOffset":1,"inputLength":MAX_FRAME_BYTES + 2})
        )
        .is_err()
    );

    let remaining = stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(remaining.content, separate_image["message"]["content"]);
    assert!(remaining.clipboard.is_none());
}

#[test]
fn clipboard_layout_must_describe_the_same_text_and_images_as_the_user_blocks() {
    let mut frame = json!({
        "type":"user",
        "message":{"role":"user","content":[
            {"type":"text","text":"before "},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"YQ=="}}
        ]},
        "noa_clipboard":{"text":"changed [Image #1]","ranges":[[8,18]]}
    });
    for layout in [
        frame["noa_clipboard"].clone(),
        json!({"text":"before [Image #1]","ranges":[[7,16]]}),
        json!({"text":"before [Image #1]","ranges":[[7,17],[7,17]]}),
        json!({"text":"before [Image #1]","ranges":[[7,17],[20,11]]}),
    ] {
        frame["noa_clipboard"] = layout;
        let mut reader = FrameReader {
            reader: io::Cursor::new(format!("{frame}\n")),
            offset: 0,
            line: 0,
            allow_empty: false,
        };
        assert!(matches!(reader.read_frame(), Err(error)
            if error.to_string().contains("clipboard image positions")));
    }
}

#[tokio::test]
async fn a_recall_leaves_images_over_the_prompt_total_queued() {
    let frame = |name: &str| {
        json!({
            "type":"user",
            "message":{"role":"user","content":[
                {"type":"text","text":format!("{name} ")},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"YQ=="}}
            ]},
            "noa_clipboard":{"text":format!("{name} [Image #1]"),"ranges":[[name.len() + 1, name.len() + 11]]}
        })
    };
    let start = json!({"type":"user","message":{"role":"user","content":"start"}});
    let wire = format!("{start}\n{}\n{}\n", frame("one"), frame("two"));
    let directory = noa_code_tools::tempdir().unwrap();
    let path = directory.path().join("input");
    std::fs::write(&path, &wire).unwrap();
    let mut stream = Stream::spawn(io::Cursor::new(wire), false, false)
        .unwrap()
        .with_background_approvals(Some(&path));
    for _ in 0..2 {
        let input = stream
            .next_turn(&mut io::sink(), no_session_control)
            .await
            .unwrap()
            .unwrap();
        if input.text != "start" {
            let (task, (uuid, content)) = input.into_task();
            stream.queue_read_input(task, uuid, content);
        }
    }
    let mut recall = |used: usize| {
        let mut output = Vec::new();
        stream
            .recall_queued_input(&mut output, "client", true, true, RecallLimit::new(used))
            .unwrap();
        let control: Value = serde_json::from_slice(&output).unwrap();
        control["response"]["response"].clone()
    };
    let blocked = recall(9 * 1024 * 1024);
    assert_eq!(blocked["recalled"], json!([]));
    assert_eq!(blocked["imageLimitReached"], true);
    let partial = recall(9 * 1024 * 1024 - 4);
    assert_eq!(partial["recalled"].as_array().unwrap().len(), 1);
}
