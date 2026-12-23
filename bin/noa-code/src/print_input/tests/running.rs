use super::*;

#[tokio::test]
async fn background_worker_sends_existing_queued_inputs_on_an_empty_send_now() {
    let frames = br#"{"type":"control_request","request_id":"empty","request":{"subtype":"interrupt","noa_queued_only":true}}
{"type":"user","message":{"role":"user","content":"already queued"}}
{"type":"control_request","request_id":"send","request":{"subtype":"interrupt","noa_queued_only":true}}"#;
    let mut stream = Stream::spawn(io::Cursor::new(frames), false, false)
        .unwrap()
        .with_background_approvals(Some(Path::new("worker/input")));
    let interrupt = Interrupt::default();
    let mut output = Vec::new();
    let result = stream
        .while_running(
            interrupt.until(std::future::pending::<()>()),
            &interrupt,
            &mut output,
            None,
            false,
            no_session_control,
        )
        .await;
    assert_eq!(result, None);
    let replies = serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[0]["response"]["request_id"], "empty");
    assert_eq!(replies[1]["response"]["request_id"], "send");
    let input = stream
        .next_input(&mut output, no_session_control, None, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(input.text, "already queued");
}

#[tokio::test]
async fn background_worker_sends_queued_messages_after_tool_results_in_the_same_turn() {
    use noa_code_core::{Message, ModelClient, ModelError, Request, Response, StopReason};
    use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
    use tokio::sync::oneshot;

    struct Model(Arc<std::sync::Mutex<Vec<Vec<Message>>>>);

    #[noa_code_core::async_trait]
    impl ModelClient for Model {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            let mut seen = self.0.lock().unwrap();
            seen.push(request.messages.to_vec());
            let (stop, block) = if seen.len() == 1 {
                (
                    StopReason::ToolUse,
                    Block::ToolCall {
                        id: "waiting-tool".into(),
                        name: "gate".into(),
                        input: json!({}),
                    },
                )
            } else {
                (StopReason::EndTurn, Block::Text("completed".into()))
            };
            Ok(Response {
                stop,
                blocks: vec![block],
                cached_input_tokens: None,
            })
        }
    }

    struct Gate(tokio::sync::Mutex<Option<oneshot::Receiver<()>>>);

    #[noa_code_core::async_trait]
    impl Tool for Gate {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "gate".into(),
                description: "Wait for the fixture to release the tool".into(),
                input_schema: json!({"type":"object"}),
            }
        }

        async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
            let receiver = self.0.lock().await.take().unwrap();
            receiver.await.unwrap();
            ToolOutput::ok("tool completed")
        }
    }

    let frames = br#"{"type":"user","message":{"role":"user","content":"initial request"}}
{"type":"user","message":{"role":"user","content":"first queued"}}
{"type":"user","message":{"role":"user","content":"second queued"}}
{"type":"user","message":{"role":"user","content":"/color red"}}
{"type":"user","message":{"role":"user","content":"after the command"}}
{"type":"control_request","request_id":"ready","request":{"subtype":"get_context_usage"}}"#;
    let mut stream = Stream::spawn(&frames[..], false, false)
        .unwrap()
        .with_background_approvals(Some(Path::new("worker/input")));
    let initial = stream
        .next_turn(&mut io::sink(), no_session_control)
        .await
        .unwrap()
        .unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (release, wait) = oneshot::channel();
    let directory = noa_code_tools::tempdir().unwrap();
    let agent = noa_code_agent::Agent {
        client: Box::new(Model(requests.clone())),
        fallback: None,
        tools: vec![Box::new(Gate(tokio::sync::Mutex::new(Some(wait))))],
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: ToolContext {
            cwd: directory.path().to_owned(),
        },
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: crate::runtime::retry(),
    };
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.worker_turn_queue =
        stream.configure_turn_queue(true, DirectorySettings::default(), None);
    let mut journal = noa_code_agent::SessionJournal::default();
    let mut release = Some(release);
    let outcome = stream
        .while_running(
            agent.run_from(
                Some(&initial.text),
                Vec::new(),
                None,
                &mut terminal,
                Some(&mut journal),
            ),
            &Interrupt::default(),
            &mut io::sink(),
            None,
            false,
            async |request| {
                assert_eq!(request["subtype"], "get_context_usage");
                release.take().unwrap().send(()).unwrap();
                SessionResponse::Context(Ok(json!({})))
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(
        journal
            .task_inputs()
            .iter()
            .flatten()
            .map(|input| input.text.as_str())
            .collect::<Vec<_>>(),
        ["first queued", "second queued"]
    );
    {
        let requests = requests.lock().unwrap();
        let continued = &requests[1];
        assert!(
            matches!(&continued[2].blocks[..], [Block::ToolResult { call_id, .. }] if call_id == "waiting-tool")
        );
        assert_eq!(
            continued[3..]
                .iter()
                .map(|message| noa_code_agent::response_text(&message.blocks))
                .collect::<Vec<_>>(),
            ["first queued", "second queued"]
        );
    }
    for expected in ["/color red", "after the command"] {
        let next = stream
            .next_turn(&mut io::sink(), no_session_control)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.text, expected);
    }
}

#[tokio::test]
async fn attached_stop_agents_requests_stop_only_after_confirmation_in_the_worker() {
    use crate::background_tasks::Spawn;
    use noa_code_core::ToolOutput;

    let tasks = Tasks::default();
    let id = crate::managed_sessions::random_session_id().unwrap();
    let output = tasks.launch(
        Spawn {
            id: id.clone(),
            description: "Hold for stop confirmation".into(),
            name: None,
            agent_type: "reviewer".into(),
            ancestors: Vec::new(),
            depth: 1,
            limit: None,
            transcript: None,
            skill: None,
        },
        |job| {
            Box::pin(async move {
                job.interrupt.until(std::future::pending::<()>()).await;
                ToolOutput::error("Stopped.")
            })
        },
    );
    assert!(!output.is_error);
    let [job]: [_; 1] = tasks.matching(&id, &[]).try_into().ok().unwrap();
    let mut stream = Stream::spawn(io::Cursor::new(Vec::<u8>::new()), false, false)
        .unwrap()
        .with_background_approvals(Some(Path::new("worker/input")));
    stream.configure_background_tasks(tasks.clone());
    let mut output = Vec::new();
    let request = json!({"subtype": crate::background_sessions::KILL_AGENTS});
    stream
        .respond(
            &mut output,
            "first".into(),
            request.clone(),
            &mut no_session_control,
            true,
        )
        .await
        .unwrap();
    assert!(!job.interrupt.requested());
    stream
        .respond(
            &mut output,
            "second".into(),
            request,
            &mut no_session_control,
            true,
        )
        .await
        .unwrap();
    assert!(job.interrupt.requested());
    let replies: Vec<Value> = io::Cursor::new(output)
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(replies[0]["response"]["request_id"], "first");
    assert_eq!(replies[1]["response"]["request_id"], "second");
    assert_eq!(
        replies[1]["response"]["response"]["message"],
        "Stop requested for 1 background subagent."
    );
    tasks.cancel_and_wait().await;
}

#[tokio::test]
async fn send_now_in_a_background_worker_moves_running_subagents_without_interrupting() {
    use crate::background_tasks::Spawn;
    use noa_code_core::ToolOutput;

    for (frame, queued) in [
        (
            r#"{"type":"user","noa_send_now":true,"message":{"role":"user","content":"the draft"}}"#,
            vec!["already queued", "the draft"],
        ),
        (
            r#"{"type":"control_request","request_id":"send","request":{"subtype":"interrupt","noa_queued_only":true}}"#,
            vec!["already queued"],
        ),
    ] {
        let frames = format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"already queued\"}}}}\n{frame}\n"
        );
        let mut stream = Stream::spawn(io::Cursor::new(frames), false, false)
            .unwrap()
            .with_background_approvals(Some(Path::new("worker/input")));
        let tasks = Tasks::default();
        stream.configure_background_tasks(tasks.clone());
        let queue = stream
            .configure_turn_queue(true, DirectorySettings::default(), None)
            .unwrap();
        let interrupt = Interrupt::default();
        let (release, wait) = tokio::sync::oneshot::channel();
        let id = crate::managed_sessions::random_session_id().unwrap();
        let work = tasks.run_foreground_agent(
            Spawn {
                id: id.clone(),
                description: "Wait for the fixture".into(),
                name: None,
                agent_type: "general-purpose".into(),
                ancestors: Vec::new(),
                depth: 1,
                limit: Some(1),
                transcript: None,
                skill: None,
            },
            Some(interrupt.clone()),
            |_| {
                Box::pin(async move {
                    wait.await.unwrap();
                    ToolOutput::ok("same subagent finished")
                })
            },
        );
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            stream.while_running(
                interrupt.until(work),
                &interrupt,
                &mut io::sink(),
                None,
                false,
                no_session_control,
            ),
        )
        .await
        .unwrap()
        .expect("send now must preserve the running turn");
        assert!(output.content.contains(&id));
        assert!(tasks.has_running_tasks());
        assert_eq!(
            std::iter::from_fn(|| queue.take_message().map(|(text, _)| text)).collect::<Vec<_>>(),
            queued
        );
        release.send(()).unwrap();
        assert!(tasks.wait_for_report().await);
        assert!(
            tasks
                .notifications()
                .iter()
                .any(|notice| notice.contains("same subagent finished"))
        );
    }
}

#[tokio::test]
async fn the_interrupt_acknowledges_queued_inputs_without_discarding_them() {
    let bytes = br#"{"type":"user","message":{"role":"user","content":"first"}}
{"type":"user","uuid":"550e8400-e29b-41d4-a716-446655440001","message":{"role":"user","content":"next"}}
{"type":"control_request","request_id":"cut","request":{"subtype":"interrupt"}}
"#;
    let mut stream = Stream::spawn(&bytes[..], false, false).unwrap();
    let mut output = Vec::new();
    let first = stream
        .next_turn(&mut output, no_session_control)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.text, "first");

    let interrupt = Interrupt::default();
    let work = interrupt.until(std::future::pending::<()>());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream.while_running(
            work,
            &interrupt,
            &mut output,
            None,
            false,
            no_session_control,
        ),
    )
    .await
    .unwrap();
    assert!(result.is_none());
    let response: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(response["response"]["request_id"], "cut");
    assert_eq!(response["response"]["subtype"], "success");
    assert_eq!(
        response["response"]["response"]["still_queued"],
        serde_json::json!(["550e8400-e29b-41d4-a716-446655440001"])
    );
    assert_eq!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .unwrap()
            .text,
        "next"
    );
    assert!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn end_session_interrupts_the_current_turn_and_discards_queued_input() {
    let bytes = br#"{"type":"user","message":{"role":"user","content":"first"}}
{"type":"user","message":{"role":"user","content":"discard this"}}
{"type":"control_request","request_id":"end","request":{"subtype":"end_session"}}
{"type":"user","message":{"role":"user","content":"discard this too"}}
"#;
    let mut stream = Stream::spawn(&bytes[..], false, false).unwrap();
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

    let interrupt = Interrupt::default();
    let work = interrupt.until(std::future::pending::<()>());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream.while_running(
            work,
            &interrupt,
            &mut output,
            None,
            false,
            no_session_control,
        ),
    )
    .await
    .expect("end_session should interrupt the active turn");
    assert!(result.is_none());
    let response: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(response["response"]["request_id"], "end");
    assert_eq!(response["response"]["subtype"], "success");
    assert!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn cancel_queued_discards_only_inputs_that_precede_the_interrupt() {
    let bytes = br#"{"type":"user","message":{"role":"user","content":"first"}}
{"type":"user","uuid":"550e8400-e29b-41d4-a716-446655440001","message":{"role":"user","content":"cancel me"}}
{"type":"user","message":{"role":"user","content":"cancel unlabelled too"}}
{"type":"control_request","request_id":"cut","request":{"subtype":"interrupt","cancel_queued":true}}
{"type":"user","uuid":"550e8400-e29b-41d4-a716-446655440002","message":{"role":"user","content":"keep me"}}
"#;
    let mut stream = Stream::spawn(&bytes[..], false, false).unwrap();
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

    let interrupt = Interrupt::default();
    let work = interrupt.until(std::future::pending::<()>());
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        stream.while_running(
            work,
            &interrupt,
            &mut output,
            None,
            false,
            no_session_control,
        ),
    )
    .await
    .unwrap();
    assert!(result.is_none());
    let response: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(
        response["response"]["response"],
        serde_json::json!({
            "still_queued": [],
            "cancelled": ["550e8400-e29b-41d4-a716-446655440001"],
        }),
    );
    assert_eq!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .unwrap()
            .text,
        "keep me"
    );
    assert!(
        stream
            .next_turn(&mut output, no_session_control)
            .await
            .unwrap()
            .is_none()
    );
}
