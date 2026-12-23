use super::*;

#[tokio::test]
async fn sdk_prompt_suggestions_drain_at_end_of_input_and_yield_to_a_queued_prompt() {
    for queued in [false, true] {
        let mut stream = Stream::spawn(&b""[..], true, false).unwrap();
        let event = json!({"type":"prompt_suggestion","suggestion":"Check the result."});
        let predicted = event.clone();
        stream.set_prompt_suggestion(Box::pin(async move {
            tokio::task::yield_now().await;
            Ok(Some(predicted))
        }));
        if queued {
            stream.queue_initial_message("Next prompt".into(), Default::default());
        }
        let mut output = Vec::new();
        let input = stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap();
        if queued {
            assert_eq!(input.unwrap().text, "Next prompt");
            assert!(
                stream
                    .next_turn(&mut output, no_session_control)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(output.is_empty());
        } else {
            assert!(input.is_none());
            assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), event);
        }
    }
}

#[tokio::test]
async fn sdk_session_start_can_queue_an_initial_message_ahead_of_the_first_prompt() {
    let bytes = br#"
{"type":"control_request","request_id":"ready","request":{"subtype":"initialize","hooks":{"SessionStart":[{"matcher":"startup","hookCallbackIds":["initial"]}]}}}
{"type":"user","message":{"role":"user","content":"host prompt"}}
"#;
    let mut stream = Stream::spawn(&bytes[..], true, false).unwrap();
    let mut output = Vec::new();
    assert!(
        stream
            .next_input(
                &mut output,
                no_session_control,
                Some((crate::sdk_hooks::StartSource::Startup, false)),
                false,
            )
            .await
            .unwrap()
            .is_none()
    );
    let response: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(response["response"]["response"]["hooks_applied"], true);
    stream.queue_initial_message("hook prompt".into(), Default::default());
    let first = stream
        .next_turn(&mut output, no_session_control)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.text, "hook prompt");
    assert_eq!(first.content, "hook prompt");
    let submitted = stream
        .next_turn(&mut output, no_session_control)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(submitted.text, "host prompt");
}
#[tokio::test]
async fn a_loop_wakeup_cancellation_received_during_a_turn_does_not_run_later() {
    let bytes = br#"{"type":"control_request","request_id":"skip","request":{"subtype":"cancel_loop_wakeup"}}
{"type":"control_request","request_id":"cut","request":{"subtype":"interrupt"}}
"#;
    let mut stream = Stream::spawn(&bytes[..], false, false).unwrap();
    let interrupt = Interrupt::default();
    let work = interrupt.until(std::future::pending::<()>());
    let mut output = Vec::new();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream.while_running(work, &interrupt, &mut output, None, false, async |_| {
            panic!("a running turn must not cancel its wakeup")
        }),
    )
    .await
    .unwrap();
    assert!(result.is_none());
    let mut responses = serde_json::Deserializer::from_slice(&output).into_iter::<Value>();
    let cancellation = responses.next().unwrap().unwrap();
    assert_eq!(cancellation["response"]["request_id"], "skip");
    assert_eq!(
        cancellation["response"]["response"]["cancelled_wakeup"],
        false
    );
    assert!(
        stream
            .next_turn(&mut io::sink(), async |_| {
                panic!("the busy cancellation must not reappear at idle")
            })
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn attached_diff_survives_stream_queueing_without_changing_the_prompt_text() {
    let frame = json!({
        "type":"user",
        "message":{"role":"user","content":"Explain it"},
        "noa_diff":{"path":"tracked.txt","patch":"@@ -1 +1 @@\n-old\n+new\n"},
    });
    let input = format!("{frame}\n");
    let mut stream = Stream::spawn(io::Cursor::new(input), false, false)
        .unwrap()
        .with_background_approvals(Some(Path::new("worker/input")));
    let first = stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap();
    let (task, (uuid, content)) = first.into_task();
    stream.queue_read_input(task, uuid, content);
    let queue = stream
        .configure_turn_queue(true, DirectorySettings::default(), None)
        .unwrap();
    assert!(queue.take_message().is_none());
    let second = stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap();
    let (task, (_, content)) = second.into_task();
    assert_eq!(task.text, "Explain it");
    assert_eq!(content, "Explain it");
    assert_eq!(task.prompt_diff.unwrap().value(), frame["noa_diff"]);
}

#[tokio::test]
async fn carried_editor_selection_survives_requeueing_without_changing_sdk_input() {
    let workspace = noa_code_tools::tempdir_in("/tmp").unwrap();
    let file = workspace.path().join("source.rs");
    std::fs::write(&file, "").unwrap();
    let selection = crate::ide::CarriedPrompt::from_record(&json!({
        "text":"Explain it","selection":{"filePath":file,"text":"the original selection"}
    }))
    .unwrap();
    let mut stream = Stream::spawn(io::Cursor::new(Vec::<u8>::new()), false, false).unwrap();
    stream.queue_initial_message(selection.text, selection.selection);
    let first = stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap();
    let (task, (uuid, content)) = first.into_task();
    stream.queue_read_input(task, uuid, content);
    let (mut task, (_, content)) = stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap()
        .into_task();
    let ide = crate::ide::Session::new(
        None,
        &crate::mcp::ServerSettings::default(),
        Arc::new(PermissionRules::default()),
        noa_code_tools::PermissionMode::Full,
        |_| false,
    );
    ide.attach(&mut task, workspace.path());
    assert_eq!(content, "Explain it");
    let blocks = task.prompt(None);
    assert_eq!(blocks[0], Block::Text("Explain it".into()));
    assert!(
        matches!(&blocks[1], Block::ModelContext(context) if context.contains("the original selection"))
    );
}
