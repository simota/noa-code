use std::sync::{Arc, Mutex};

use noa_code_core::{Block, Message, Provider, Response, Role, StopReason, ToolOutput};
use serde_json::Value;
use serde_json::json;

use super::support::{Log, Scripted, agent, call, flaky, reply, report_blocks};
use crate::*;

#[tokio::test]
async fn final_report_includes_all_text_and_preserves_history() {
    let blocks = report_blocks();
    let agent = agent(vec![Response {
        blocks: blocks.clone(),
        stop: StopReason::EndTurn,
        cached_input_tokens: None,
    }]);
    let history = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("previous task".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("previous answer".into())],
        },
    ];
    let mut observer = Log::default();
    let outcome = agent
        .run_from(
            Some("next task"),
            history.clone(),
            Some(StopReason::EndTurn),
            &mut observer,
            None,
        )
        .await
        .unwrap();

    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "First finding.\n第二の指摘。");
    assert_eq!(outcome.messages[..history.len()], history);
    assert_eq!(outcome.messages.last().unwrap().blocks, blocks);
    assert_eq!(observer.0, ["text:First finding.\n", "text:第二の指摘。"]);
}

#[tokio::test]
async fn resumed_final_report_includes_all_text_and_keeps_saved_messages() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let mut session = Session::create(
        &path,
        SessionConfig {
            cwd: directory.path().into(),
            provider: "anthropic".into(),
            model: "mock".into(),
            effort: "high".into(),
            permissions: "read-only".into(),
            compaction: true,
            system: "context".into(),
            agent: None,
        },
    )
    .unwrap();
    let message = Message {
        role: Role::Assistant,
        blocks: report_blocks(),
    };
    session
        .append(&message, Some(&StopReason::EndTurn))
        .unwrap();
    drop(session);
    let saved_bytes = std::fs::read(&path).unwrap();
    let session = Session::open(&path).unwrap();
    let mut observer = Log::default();
    let outcome = agent(Vec::new())
        .run_from(
            None,
            session.messages.clone(),
            session.stop.clone(),
            &mut observer,
            None,
        )
        .await
        .unwrap();

    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "First finding.\n第二の指摘。");
    assert_eq!(outcome.messages, [message]);
    assert_eq!(std::fs::read(&path).unwrap(), saved_bytes);
    assert!(observer.0.is_empty());
}

#[tokio::test]
async fn final_report_preserves_single_text_and_empty_responses() {
    for (blocks, expected) in [
        (vec![Block::Text("single".into())], "single"),
        (vec![Block::Text(String::new())], ""),
        (
            vec![Block::Opaque {
                provider: Provider::Anthropic,
                raw: json!({"type":"thinking","signature":"unchanged"}),
            }],
            "",
        ),
        (Vec::new(), ""),
    ] {
        let outcome = agent(vec![Response {
            blocks: blocks.clone(),
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        }])
        .run("task", &mut Log::default())
        .await
        .unwrap();
        assert_eq!(outcome.final_text, expected);
        assert_eq!(outcome.messages.last().unwrap().blocks, blocks);
        let history = outcome.messages;
        let resumed = agent(Vec::new())
            .run_from(
                None,
                history.clone(),
                Some(StopReason::EndTurn),
                &mut Log::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(resumed.final_text, expected);
        assert_eq!(resumed.messages, history);
    }
}

#[tokio::test]
async fn queued_messages_follow_the_tool_results_in_the_next_request() {
    #[derive(Default)]
    struct QueuedObserver {
        pending: std::collections::VecDeque<QueuedInput>,
        seen: Vec<Message>,
    }

    impl Observer for QueuedObserver {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}

        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {
            self.pending.extend([
                QueuedInput {
                    text: "follow-up one".into(),
                    context: vec!["The selection submitted with follow-up one.".into()],
                },
                QueuedInput::plain("follow-up two".into()),
            ]);
        }

        fn take_queued_input(&mut self, _: &std::path::Path) -> Option<QueuedInput> {
            self.pending.pop_front()
        }

        fn on_user_input(&mut self, message: &Message) {
            self.seen.push(message.clone());
        }
    }

    let mut agent = agent(Vec::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    agent.client = Box::new(Scripted {
        seen: seen.clone(),
        responses: Mutex::new(vec![
            Response {
                blocks: vec![call("a", "echo", json!({"say": "result"}))],
                stop: StopReason::ToolUse,
                cached_input_tokens: None,
            },
            Response {
                blocks: vec![Block::Text("done".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            },
        ]),
    });
    let mut observer = QueuedObserver::default();
    let mut journal = SessionJournal::default();
    let outcome = agent
        .run_from(
            Some("first"),
            Vec::new(),
            None,
            &mut observer,
            Some(&mut journal),
        )
        .await
        .unwrap();
    let requests = seen.lock().unwrap();
    let initial = &requests[0];
    let continued = &requests[1];
    assert_eq!(initial.len(), 1);
    assert_eq!(&continued[..initial.len()], initial);
    assert!(
        matches!(&continued[2].blocks[..], [Block::ToolResult { call_id, .. }] if call_id == "a")
    );
    assert_eq!(
        continued[3].blocks,
        [
            Block::Text("follow-up one".into()),
            Block::ModelContext("The selection submitted with follow-up one.".into()),
        ]
    );
    assert_eq!(continued[4].blocks, [Block::Text("follow-up two".into())]);
    assert_eq!(continued, &outcome.messages[..5]);
    assert_eq!(observer.seen.len(), 3);
    assert_eq!(
        journal.task_inputs()[1].as_ref().unwrap().text,
        "follow-up one"
    );
    assert_eq!(
        journal.task_inputs()[2].as_ref().unwrap().text,
        "follow-up two"
    );
}

#[tokio::test]
async fn budget_stop_saves_the_metered_reply_and_closes_its_unstarted_tools() {
    #[derive(Default)]
    struct Limit {
        exhausted: bool,
        calls: usize,
    }

    impl Observer for Limit {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {
            self.calls += 1;
        }
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
        fn record_request_usage(&mut self, _: &RecordedUsage) -> std::io::Result<()> {
            self.exhausted = true;
            Ok(())
        }
        fn budget_exhausted(&self) -> bool {
            self.exhausted
        }
    }

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("budget.jsonl");
    let mut session = Session::create(
        &path,
        SessionConfig {
            cwd: root.path().into(),
            provider: "anthropic".into(),
            model: "fixture".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: "context".into(),
            agent: None,
        },
    )
    .unwrap();
    let agent = agent(vec![Response {
        blocks: vec![call("a", "echo", json!({"say":"unused"}))],
        stop: StopReason::ToolUse,
        cached_input_tokens: Some(23),
    }]);
    let mut observer = Limit::default();
    let outcome = agent
        .run_from(
            Some("task"),
            Vec::new(),
            None,
            &mut observer,
            Some(&mut session),
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::Other(BUDGET_LIMIT_REACHED.into()));
    assert_eq!(observer.calls, 0);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, outcome.messages);
    assert_eq!(saved.stop, Some(outcome.stop));
    assert_eq!(
        saved.context.recorded_usage[0]
            .tokens
            .cache_read_input_tokens,
        Some(23)
    );
    assert!(matches!(
        saved.messages[2].blocks.as_slice(),
        [Block::ToolResult { is_error: true, content, .. }] if content == "Tool call was not started."
    ));
}

#[tokio::test]
async fn history_sent_each_turn_is_append_only() {
    let responses = vec![
        Response {
            blocks: vec![call("a", "echo", json!({}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("ok".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ];
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = agent(Vec::new());
    agent.client = Box::new(Scripted {
        responses: Mutex::new(responses),
        seen: seen.clone(),
    });
    agent.run("task", &mut Log::default()).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1][..seen[0].len()], seen[0][..]);
}

#[tokio::test]
async fn resumed_tool_call_is_reported_as_interrupted_without_repeating_it() {
    let mut agent = agent(Vec::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    agent.client = Box::new(Scripted {
        responses: Mutex::new(vec![Response {
            blocks: vec![Block::Text("recovered".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: Some(4096),
        }]),
        seen: seen.clone(),
    });
    let history = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("original task".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![call("pending", "echo", json!({"say":"never execute"}))],
        },
    ];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.jsonl");
    let config = SessionConfig {
        cwd: dir.path().into(),
        provider: "anthropic".into(),
        model: "mock".into(),
        effort: "low".into(),
        permissions: "read-only".into(),
        compaction: false,
        system: "s".into(),
        agent: None,
    };
    drop(Session::save(&path, config, &history, Some(&StopReason::ToolUse)).unwrap());
    let mut saved = Session::open(&path).unwrap();
    let messages = std::mem::take(&mut saved.messages);
    let stop = saved.stop.take();
    let mut log = Log::default();
    let outcome = agent
        .run_from(None, messages, stop, &mut log, Some(&mut saved))
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0][..2], history);
    assert!(
        matches!(&seen[0][2].blocks[0], Block::ToolResult { call_id, is_error:true, content, .. } if call_id=="pending" && content == UNKNOWN_TOOL_OUTCOME)
    );
    assert_eq!(outcome.final_text, "recovered");
    assert!(!log.0.iter().any(|entry| entry.starts_with("call:")));
    assert_eq!(Session::read(&path).unwrap().messages, outcome.messages);
}

#[test]
fn a_stopped_prompt_keeps_the_resumed_tool_batch_and_remains_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("resumed.jsonl");
    let config = SessionConfig {
        cwd: dir.path().into(),
        provider: "anthropic".into(),
        model: "mock".into(),
        effort: "low".into(),
        permissions: "read-only".into(),
        compaction: false,
        system: "s".into(),
        agent: None,
    };
    let previous = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("first prompt".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![call("pending", "echo", json!({"say":"unexecuted"}))],
        },
    ];
    drop(Session::save(&path, config, &previous, Some(&StopReason::ToolUse)).unwrap());
    let mut journal = Session::open(&path).unwrap();
    let mut messages = std::mem::take(&mut journal.messages);
    let stop = journal.stop.take();
    let kept = vec![Block::Text("second prompt".into())];
    let stop = agent(Vec::new())
        .keep_stopped_prompt(
            kept.clone(),
            &mut messages,
            stop.as_ref(),
            &mut Log::default(),
            &mut journal,
        )
        .unwrap();
    drop(journal);
    let replay = Session::read(&path).unwrap();
    assert_eq!(replay.messages, messages);
    assert_eq!(messages[..2], previous);
    assert!(matches!(
        messages[2].blocks.as_slice(),
        [Block::ToolResult {call_id, is_error: true, content, ..}]
            if call_id == "pending" && content == UNKNOWN_TOOL_OUTCOME
    ));
    assert_eq!(
        messages[3],
        Message {
            role: Role::User,
            blocks: kept
        }
    );
    assert_eq!(replay.stop, Some(StopReason::EndTurn));
    assert_eq!(replay.stop, Some(stop));
}

#[tokio::test]
async fn a_follow_up_answers_tool_calls_left_by_a_reply_that_did_not_ask_for_them() {
    for stop in [
        StopReason::MaxTokens,
        StopReason::Refusal(None),
        StopReason::Other("stop_sequence".into()),
    ] {
        let (agent, seen) = flaky(vec![reply(
            vec![Block::Text("next".into())],
            StopReason::EndTurn,
        )]);
        let truncated = Message {
            role: Role::Assistant,
            blocks: vec![
                Block::Text("Writing the file".into()),
                call("cut", "echo", json!({"INVALID_JSON": "{\"say\":\"hal"})),
            ],
        };
        let history = vec![
            Message {
                role: Role::User,
                blocks: vec![Block::Text("task".into())],
            },
            truncated.clone(),
        ];
        let mut log = Log::default();
        let stopped = agent
            .run_from(None, history.clone(), Some(stop.clone()), &mut log, None)
            .await
            .unwrap();
        assert_eq!(stopped.stop, stop);
        assert_eq!(stopped.messages, history);
        assert!(seen.lock().unwrap().is_empty());

        let outcome = agent
            .run_from(
                Some("try again"),
                history.clone(),
                Some(stop.clone()),
                &mut log,
                None,
            )
            .await
            .unwrap();
        assert_eq!(outcome.final_text, "next", "{stop:?}");
        let sent = seen.lock().unwrap()[0].clone();
        assert_eq!(sent[..2], history);
        assert!(
            matches!(&sent[2].blocks[..], [Block::ToolResult { call_id, is_error: true, content, .. }]
                    if call_id == "cut" && content.contains("not run")),
            "{stop:?}: {:?}",
            sent[2]
        );
        assert_eq!(sent[3].blocks, [Block::Text("try again".into())]);
        assert!(!log.0.iter().any(|entry| entry.starts_with("call:")));
    }
}
