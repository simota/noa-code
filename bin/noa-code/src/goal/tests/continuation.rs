use super::*;

#[tokio::test]
async fn attached_clear_cancels_the_evaluator_and_keeps_the_follow_up() {
    attached_input_during_evaluation(
        &[br#"{"type":"user","message":{"role":"user","content":"/goal cancel"},"noa_send_now":true}
{"type":"user","message":{"role":"user","content":"A follow-up question"}}
"#],
        &["A follow-up question"],
        None,
        None,
    )
    .await;
}

#[tokio::test]
async fn attached_follow_up_reaches_the_next_turn_before_goal_continuation() {
    attached_input_during_evaluation(
        &[
            br#"{"type":"user","message":{"role":"user","content":"/goal"}}
{"type":"control_request","request_id":"queue-ready","request":{"subtype":"get_context_usage"}}
"#,
            br#"{"type":"user","message":{"role":"user","content":"A follow-up question"}}
"#,
        ],
        &["A follow-up question"],
        Some(CONDITION),
        Some("Goal active: Report the number of tests passing."),
    )
    .await;
}

async fn attached_input_during_evaluation(
    frames: &[&[u8]],
    queued_inputs: &[&str],
    saved_goal: Option<&str>,
    report_heading: Option<&str>,
) {
    use std::io::{BufReader, Write};

    struct WaitingEvaluator(Arc<tokio::sync::Notify>);

    #[noa_code_core::async_trait]
    impl ModelClient for WaitingEvaluator {
        async fn send(
            &self,
            _: &Request<'_>,
            _: &mut (dyn for<'a> FnMut(&'a str) + Send),
        ) -> Result<Response, ModelError> {
            self.0.notify_one();
            std::future::pending().await
        }
    }

    let workspace = noa_code_tools::tempdir().unwrap();
    let worker = Script::new(["I have checked the available evidence."]);
    let requests = worker.requests.clone();
    let evaluation_started = Arc::new(tokio::sync::Notify::new());
    let agent = Agent {
        client: Box::new(worker),
        fallback: None,
        tools: Vec::new(),
        system: String::new(),
        system_update: Default::default(),
        file_instructions: None,
        cx: ToolContext {
            cwd: workspace.path().to_owned(),
        },
        additional_directories: Vec::new(),
        max_turns: 10,
        retry: crate::runtime::retry(),
    };
    let mut journal = SessionJournal::default();
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.goal.set(&mut journal, CONDITION).unwrap();
    let path = workspace.path().join("goal.jsonl");
    journal
        .save(
            &path,
            &noa_code_agent::SessionConfig {
                cwd: workspace.path().to_owned(),
                provider: "anthropic".into(),
                model: "fixture".into(),
                effort: "low".into(),
                permissions: "read-only".into(),
                compaction: false,
                system: agent.system.clone(),
                agent: None,
            },
            &[],
        )
        .unwrap();
    terminal.goal.prepare(
        Some(Evaluator {
            client: Box::new(WaitingEvaluator(evaluation_started.clone())),
            model: "fixture-evaluator".into(),
            usage: journal.usage_recorder(),
            spend: terminal.background.spend().clone(),
        }),
        0,
    );
    let (reader, mut writer) = io::pipe().unwrap();
    let mut stream = crate::print_input::Stream::spawn(BufReader::new(reader), false, false)
        .unwrap()
        .with_background_approvals(Some(&workspace.path().join("input")));
    writer
        .write_all(
            br#"{"type":"control_request","request_id":"init","request":{"subtype":"initialize","hooks":{"UserPromptSubmit":[{"hookCallbackIds":["check"]}]}}}
{"type":"user","message":{"role":"user","content":"Start working"}}
"#,
        )
        .unwrap();
    let mut output = Vec::new();
    let initial = stream
        .next_turn(&mut output, async |_| {
            unreachable!("test stream only initializes")
        })
        .await
        .unwrap()
        .unwrap();
    assert!(stream.hooks().has_prompt());
    stream.configure_goal_turn(
        terminal
            .goal
            .begin_turn_control(Some(TurnControlMode::Interactive), journal.context()),
    );
    terminal.worker_turn_queue =
        stream.configure_turn_queue(true, crate::settings::DirectorySettings::default(), None);
    let turn = Interrupt::default();
    let queue_ready = Notify::new();
    let reader_ready = &queue_ready;
    let run = async {
        let (outcome, ()) = tokio::join!(
            stream.while_running(
                agent.run_from(
                    Some(&initial.text),
                    Vec::new(),
                    None,
                    &mut terminal,
                    Some(&mut journal),
                ),
                &turn,
                &mut output,
                None,
                true,
                async |request| {
                    assert_eq!(request["subtype"], "get_context_usage");
                    queue_ready.notify_one();
                    crate::print_input::SessionResponse::Context(Ok(json!({})))
                },
            ),
            async move {
                evaluation_started.notified().await;
                let (last, before) = frames.split_last().unwrap();
                for frames in before {
                    writer.write_all(frames).unwrap();
                    reader_ready.notified().await;
                }
                writer.write_all(last).unwrap();
            },
        );
        outcome.unwrap()
    };
    let outcome = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("the turn finishes while the evaluator is waiting");

    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "I have checked the available evidence.");
    assert_eq!(requests.lock().unwrap().len(), 1);
    assert!(!turn.requested());
    let events = serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .collect::<Vec<_>>();
    let report = events
        .iter()
        .take_while(|event| event["response"]["request_id"] != "queue-ready")
        .find(|event| event["subtype"] == "goal_status")
        .and_then(|event| event["content"].as_str());
    assert_eq!(report.and_then(|text| text.lines().next()), report_heading);
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.messages, outcome.messages);
    assert_eq!(saved.context.goal.as_deref(), saved_goal);
    assert!(saved.context.goal_evaluations.is_empty());
    for text in queued_inputs {
        let input = stream
            .next_turn(&mut output, async |_| unreachable!())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(input.text, *text);
    }
    assert!(
        stream
            .next_turn(&mut output, async |_| unreachable!())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn goal_observer_continues_with_evidence_and_finishes_an_achieved_goal() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let worker = Script::new(["I will check.", "Six tests passed."]);
    let work_requests = worker.requests.clone();
    let evaluator = Script::new([CONTINUE, ACHIEVED]);
    let evaluation_requests = evaluator.requests.clone();
    let agent = Agent {
        client: Box::new(worker),
        fallback: None,
        tools: Vec::new(),
        system: "Work on the task.".into(),
        system_update: Default::default(),
        file_instructions: None,
        cx: ToolContext {
            cwd: workspace.path().to_owned(),
        },
        additional_directories: Vec::new(),
        max_turns: 10,
        retry: crate::runtime::retry(),
    };
    let mut journal = SessionJournal::default();
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.goal.set(&mut journal, CONDITION).unwrap();
    terminal.goal.prepare(
        Some(Evaluator {
            client: Box::new(evaluator),
            model: "fixture-evaluator".into(),
            usage: journal.usage_recorder(),
            spend: terminal.background.spend().clone(),
        }),
        0,
    );
    let outcome = agent
        .run_from(
            Some(CONDITION),
            Vec::new(),
            None,
            &mut terminal,
            Some(&mut journal),
        )
        .await
        .unwrap();
    let notice = terminal
        .goal
        .finish(&mut journal, outcome.messages.len(), &outcome.stop)
        .unwrap()
        .unwrap();
    assert_eq!(notice["content"], "Goal achieved: The count is six.");
    assert_eq!(outcome.final_text, "Six tests passed.");
    assert_eq!(outcome.stop, StopReason::EndTurn);
    let requests = work_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].iter().flat_map(|message| &message.blocks).any(
        |block| matches!(block, Block::ModelContext(text) if text.contains("Provide the count."))
    ));
    let requests = evaluation_requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let [Block::Text(input)] = requests[1][0].blocks.as_slice() else {
        panic!("expected evaluator evidence")
    };
    let data: Value = serde_json::from_str(input).unwrap();
    assert_eq!(data["condition"], CONDITION);
    assert!(
        data["transcript"]
            .as_array()
            .unwrap()
            .contains(&json!("Assistant: Six tests passed."))
    );
    let report = terminal.goal.status(journal.context());
    assert!(report.contains("Turns evaluated: 2"));
    assert!(report.contains("Goal achieved:"));
    assert!(report.contains("Tokens: 4"));
    let control = terminal
        .goal
        .begin_turn_control(Some(TurnControlMode::Interactive), journal.context())
        .unwrap();
    assert_eq!(control.status(), report);
    let evaluations = &journal.context().goal_evaluations;
    assert_eq!(evaluations.len(), 2);
    assert_eq!(evaluations[0].0, 2);
    assert_eq!(evaluations[0].1.verdict, GoalVerdict::Continue);
    assert_eq!(evaluations[1].0, outcome.messages.len());
    assert_eq!(evaluations[1].1.verdict, GoalVerdict::Achieved);
    assert!(journal.context().goal.is_none());
    let session = workspace.path().join("goal.jsonl");
    journal
        .save(
            &session,
            &noa_code_agent::SessionConfig {
                cwd: workspace.path().to_owned(),
                provider: "anthropic".into(),
                model: "fixture".into(),
                effort: "low".into(),
                permissions: "read-only".into(),
                compaction: false,
                system: agent.system.clone(),
                agent: None,
            },
            &outcome.messages,
        )
        .unwrap();
    let saved = noa_code_agent::Session::read(&session).unwrap();
    assert_eq!(saved_status(Some(&saved.context)), report);
    assert_eq!(saved.messages, outcome.messages);
    assert_eq!(
        saved.context.goal_evaluations,
        journal.context().goal_evaluations
    );
    let transcript = crate::tui::transcript::Live::from_saved(&saved).attached_text();
    let continued = transcript.find("Goal still active").unwrap();
    let second_answer = transcript.find("Six tests passed.").unwrap();
    let achieved = transcript.find("Goal achieved").unwrap();
    assert!(continued < second_answer && second_answer < achieved);
}

#[tokio::test]
async fn goal_without_tool_progress_pauses_and_keeps_the_saved_condition() {
    let mut journal = SessionJournal::default();
    let mut goal = Session::default();
    goal.set(&mut journal, CONDITION).unwrap();
    goal.prepare(
        Some(Evaluator {
            client: Box::new(Script::new([CONTINUE; 3])),
            model: "fixture-evaluator".into(),
            usage: journal.usage_recorder(),
            spend: crate::usage_view::Spend::with_limit(None),
        }),
        0,
    );
    for iteration in 1..=3 {
        let mut feedback = HookFeedback::default();
        goal.before_stop(
            StopCheck {
                last_assistant_message: "Working",
                messages: &[],
                active: false,
                consecutive: 0,
            },
            &mut feedback,
            None,
        )
        .await;
        assert_eq!(feedback.context.is_empty(), iteration == 3);
        if iteration == 3 {
            assert!(
                feedback.notices[0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("Goal paused after 3")
            );
        }
    }
    assert!(
        goal.finish(&mut journal, 0, &StopReason::EndTurn)
            .unwrap()
            .is_none()
    );
    assert_eq!(journal.context().goal.as_deref(), Some(CONDITION));
    assert!(
        goal.status(journal.context())
            .contains("Turns evaluated: 3")
    );
}

#[tokio::test]
async fn running_status_tracks_the_latest_evaluation_and_an_explicit_clear() {
    let mut journal = SessionJournal::default();
    let mut goal = Session::default();
    goal.set(&mut journal, CONDITION).unwrap();
    let control = goal
        .begin_turn_control(Some(TurnControlMode::Interactive), journal.context())
        .unwrap();
    assert!(!control.status().contains("Turns evaluated:"));
    goal.prepare(Some(evaluator(&journal, [CONTINUE])), 0);
    let check = StopCheck {
        last_assistant_message: "I will check.",
        messages: &[],
        active: false,
        consecutive: 0,
    };
    goal.before_stop(check, &mut HookFeedback::default(), None)
        .await;
    let report = control.status();
    assert!(
        report.contains("Tokens: 1\nTurns evaluated: 1\nLatest evaluation: Provide the count.")
    );
    goal.clear(Some(&mut journal)).unwrap();
    assert_eq!(control.status(), EMPTY);
}

#[tokio::test]
async fn goal_only_records_achievement_after_the_turn_passes_verification() {
    use noa_code_agent::MessageLog;

    let mut goal = Session::default();
    let mut journal = SessionJournal::default();
    let history = [Message {
        role: Role::Assistant,
        blocks: vec![Block::Text("The result is unavailable.".into())],
    }];
    goal.set(&mut journal, CONDITION).unwrap();
    journal
        .append(&history[0], Some(&StopReason::EndTurn))
        .unwrap();
    let check = StopCheck {
        last_assistant_message: "The result is unavailable.",
        messages: &history,
        active: false,
        consecutive: 0,
    };
    goal.prepare(Some(evaluator(&journal, [ACHIEVED])), 0);
    goal.before_stop(check, &mut HookFeedback::default(), None)
        .await;
    goal.finish(
        &mut journal,
        history.len(),
        &StopReason::Other("verification rejected".into()),
    )
    .unwrap();
    assert_eq!(journal.context().goal.as_deref(), Some(CONDITION));
    assert!(journal.context().goal_evaluations.is_empty());

    let impossible = r#"{"verdict":"impossible","reason":"The tests were removed."}"#;
    goal.prepare(Some(evaluator(&journal, [impossible])), 0);
    goal.before_stop(check, &mut HookFeedback::default(), None)
        .await;
    let report = goal
        .finish(&mut journal, history.len(), &StopReason::EndTurn)
        .unwrap()
        .unwrap();
    assert_eq!(
        report["content"],
        "Goal cleared as impossible: The tests were removed."
    );
    assert!(journal.context().goal.is_none());
    let [(after, evaluation)] = journal.context().goal_evaluations.as_slice() else {
        panic!("expected one impossible goal evaluation");
    };
    assert_eq!(*after, history.len());
    assert_eq!(evaluation.verdict, GoalVerdict::Impossible);
    assert_eq!(evaluation.reason, "The tests were removed.");
}

#[tokio::test]
async fn goal_pauses_when_the_evaluator_returns_a_blank_display_reason() {
    let mut goal = Session::default();
    let mut journal = SessionJournal::default();
    goal.set(&mut journal, CONDITION).unwrap();
    let invalid = r#"{"verdict":"continue","reason":"\u001b "}"#;
    goal.prepare(Some(evaluator(&journal, [invalid])), 0);
    let mut feedback = HookFeedback::default();
    goal.before_stop(
        StopCheck {
            last_assistant_message: "",
            messages: &[],
            active: false,
            consecutive: 0,
        },
        &mut feedback,
        None,
    )
    .await;
    assert!(feedback.goal_evaluation.is_none());
    assert!(feedback.context.is_empty());
    assert!(
        feedback.notices[0]["content"]
            .as_str()
            .unwrap()
            .contains("Goal paused:")
    );
    assert_eq!(journal.context().goal.as_deref(), Some(CONDITION));
}
