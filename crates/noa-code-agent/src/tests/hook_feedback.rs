use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use noa_code_core::{Block, Message, ModelError, StopReason, ToolOutput};
use serde_json::Value;
use serde_json::json;

use super::support::{Scripted, agent, call, reply};
use crate::*;

#[tokio::test]
async fn stop_feedback_stays_in_history_and_a_tool_call_resets_the_continuation_count() {
    struct Gate {
        path: PathBuf,
        checks: Mutex<Vec<(String, bool, usize)>>,
        schedule: TurnSchedule,
        events: Vec<TurnEvent>,
    }

    #[async_trait]
    impl TurnDriver for Gate {
        async fn advance(&mut self, event: TurnEvent) -> Result<TurnStep, ModelError> {
            self.events.push(event.clone());
            self.schedule.advance(event)
        }
    }

    impl Observer for Gate {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}

        fn turn_driver(&mut self) -> Option<&mut dyn TurnDriver> {
            Some(self)
        }

        fn before_stop<'a>(
            &'a self,
            check: StopCheck<'a>,
            _: Option<&'a Interrupt>,
        ) -> HookResponse<'a> {
            Box::pin(async move {
                let saved = Session::read(&self.path).unwrap();
                assert_eq!(
                    response_text(&saved.messages.last().unwrap().blocks),
                    check.last_assistant_message
                );
                self.checks.lock().unwrap().push((
                    check.last_assistant_message.into(),
                    check.active,
                    check.consecutive,
                ));
                let context = match check.last_assistant_message {
                    "first draft" => vec!["Check your work.".into()],
                    "checked draft" => vec!["Report the evidence.".into()],
                    "final answer" => Vec::new(),
                    other => panic!("unexpected response: {other}"),
                };
                HookFeedback {
                    context,
                    ..HookFeedback::default()
                }
            })
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("stop.jsonl");
    let config = SessionConfig {
        cwd: directory.path().into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "low".into(),
        permissions: "read-only".into(),
        compaction: false,
        system: "s".into(),
        agent: None,
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = agent(Vec::new());
    agent.client = Box::new(Scripted {
        responses: Mutex::new(vec![
            reply(vec![Block::Text("first draft".into())], StopReason::EndTurn).unwrap(),
            reply(
                vec![call("check", "echo", json!({"say":"evidence"}))],
                StopReason::ToolUse,
            )
            .unwrap(),
            reply(
                vec![Block::Text("checked draft".into())],
                StopReason::EndTurn,
            )
            .unwrap(),
            reply(
                vec![Block::Text("final answer".into())],
                StopReason::EndTurn,
            )
            .unwrap(),
        ]),
        seen: seen.clone(),
    });
    let mut session = Session::create(&path, config).unwrap().into_journal();
    let mut gate = Gate {
        path: path.clone(),
        checks: Mutex::default(),
        schedule: TurnSchedule::default(),
        events: Vec::new(),
    };
    let outcome = agent
        .run_from(
            Some("complete the task"),
            Vec::new(),
            None,
            &mut gate,
            Some(&mut session),
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "final answer");
    assert_eq!(
        gate.events,
        [
            TurnEvent::Start {
                max_rounds: agent.max_turns,
                resuming: false
            },
            TurnEvent::Model(StopReason::EndTurn),
            TurnEvent::StopHook { blocked: true },
            TurnEvent::Model(StopReason::ToolUse),
            TurnEvent::PrepareTools(vec![false]),
            TurnEvent::DispatchTools { serial: false },
            TurnEvent::ToolGroupComplete,
            TurnEvent::Tools {
                final_answer: false
            },
            TurnEvent::Model(StopReason::EndTurn),
            TurnEvent::StopHook { blocked: true },
            TurnEvent::Model(StopReason::EndTurn),
            TurnEvent::StopHook { blocked: false },
        ]
    );
    assert_eq!(
        gate.checks.into_inner().unwrap(),
        [
            ("first draft".into(), false, 0),
            ("checked draft".into(), true, 0),
            ("final answer".into(), true, 1),
        ]
    );
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[3][..requests[1].len()], requests[1]);
    assert_eq!(
        requests[1].last().unwrap().blocks,
        [Block::ModelContext("Check your work.".into())]
    );
    assert_eq!(
        requests[3].last().unwrap().blocks,
        [Block::ModelContext("Report the evidence.".into())]
    );
    assert_eq!(Session::read(&path).unwrap().messages, outcome.messages);
    assert_eq!(session.task_inputs().len(), 1);
}

#[tokio::test]
async fn batch_feedback_reaches_the_next_request_and_replays_without_creating_a_prompt() {
    struct BatchObserver(PathBuf);

    impl Observer for BatchObserver {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}

        fn tool_interceptor(&self) -> Option<&dyn ToolInterceptor> {
            Some(self)
        }
    }

    impl ToolInterceptor for BatchObserver {
        fn prepare<'a>(
            &'a self,
            _: ToolInvocation<'a>,
            _: Option<&'a Interrupt>,
        ) -> BoxFuture<'a, ToolPreparation> {
            Box::pin(async { ToolPreparation::default() })
        }

        fn complete<'a>(
            &'a self,
            _: ToolInvocation<'a>,
            _: &'a ToolOutput,
            _: Duration,
            _: Option<&'a Interrupt>,
        ) -> BoxFuture<'a, ToolFeedback> {
            Box::pin(async { ToolFeedback::default() })
        }

        fn has_batch_hook(&self) -> bool {
            true
        }

        fn complete_batch<'a>(
            &'a self,
            calls: &'a [BatchToolCall],
            results: &'a Message,
            _: Option<&'a Interrupt>,
        ) -> BoxFuture<'a, HookFeedback> {
            Box::pin(async move {
                assert_eq!(
                    calls
                        .iter()
                        .map(|call| call.id.as_str())
                        .collect::<Vec<_>>(),
                    ["first", "missing"]
                );
                let saved = Session::read(&self.0).unwrap();
                assert_eq!(saved.messages.last().unwrap(), results);
                HookFeedback {
                    context: vec!["completed batch guidance".into()],
                    ..HookFeedback::default()
                }
            })
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("batch.jsonl");
    let config = SessionConfig {
        cwd: directory.path().into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "low".into(),
        permissions: "read-only".into(),
        compaction: false,
        system: "s".into(),
        agent: None,
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = agent(Vec::new());
    agent.client = Box::new(Scripted {
        responses: Mutex::new(vec![
            reply(
                vec![
                    call("first", "echo", json!({"say":"actual result"})),
                    call("missing", "absent", json!({})),
                ],
                StopReason::ToolUse,
            )
            .unwrap(),
            reply(vec![Block::Text("complete".into())], StopReason::EndTurn).unwrap(),
        ]),
        seen: seen.clone(),
    });
    let mut journal = Session::create(&path, config).unwrap();
    let outcome = agent
        .run_from(
            Some("run the tools"),
            Vec::new(),
            None,
            &mut BatchObserver(path.clone()),
            Some(&mut journal),
        )
        .await
        .unwrap();
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1][..requests[0].len()], requests[0]);
    let context = requests[1].last().unwrap();
    assert_eq!(
        context.blocks,
        [Block::ModelContext("completed batch guidance".into())]
    );
    assert!(!context.has_user_input());
    assert_eq!(Session::read(&path).unwrap().messages, outcome.messages);
    drop(journal);
    assert_eq!(
        Session::open(&path)
            .unwrap()
            .into_journal()
            .task_inputs()
            .len(),
        1
    );
}
