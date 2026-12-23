use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{
    Block, Message, ModelClient, ModelError, ModelUpdate, Request, Response, Role, StopReason,
    TOOL_RESULT_MAX_CHARS, TokenUsage, Tool, ToolContext, ToolOutput, ToolSearchCatalog, ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use super::support::{CountingTool, Echo, HeldTool, Log, Scripted, agent, call, reply};
use crate::*;

#[tokio::test]
async fn tool_run_observer_wraps_execution_before_result_delivery() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COMPLETIONS: AtomicUsize = AtomicUsize::new(0);

    struct CompletionObserver;

    impl Observer for CompletionObserver {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn tool_run_observer(&self) -> Option<ToolRunObserver> {
            Some(|run| {
                Box::pin(async move {
                    let result = run.await;
                    COMPLETIONS.fetch_add(1, Ordering::SeqCst);
                    result
                })
            })
        }
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {
            assert_eq!(COMPLETIONS.load(Ordering::SeqCst), 1);
        }
    }

    let agent = agent(vec![
        Response {
            blocks: vec![
                call("known", "echo", json!({"say": "hello"})),
                call("unknown", "missing", json!({})),
            ],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("finished".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let outcome = agent
        .run("use the tools", &mut CompletionObserver)
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "finished");
    assert_eq!(COMPLETIONS.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_permission_transition_cannot_share_a_batch_with_actions() {
    struct Transition;

    #[async_trait]
    impl Tool for Transition {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "transition".into(),
                description: String::new(),
                input_schema: serde_json::json!({"type": "object"}),
            }
        }

        fn must_be_called_alone(&self) -> bool {
            true
        }

        async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
            panic!("a transition in a mixed batch must not run")
        }
    }

    let mut agent = agent(vec![
        reply(
            vec![
                call("transition", "transition", json!({})),
                call("echo", "echo", json!({"say":"mixed batch"})),
            ],
            StopReason::ToolUse,
        )
        .unwrap(),
        reply(Vec::new(), StopReason::EndTurn).unwrap(),
    ]);
    agent.tools = vec![Box::new(Transition), Box::new(Echo)];
    let outcome = agent.run("task", &mut Log::default()).await.unwrap();
    let results = &outcome.messages[2];
    assert_eq!(results.blocks.len(), 2);
    assert!(results.blocks.iter().all(|block| matches!(
        block,
        Block::ToolResult { is_error: true, content, .. }
            if content.contains("called alone")
    )));
}

#[tokio::test]
async fn checks_tool_availability_again_after_the_model_requests_a_call() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Gate(Arc<AtomicBool>);

    #[async_trait]
    impl Tool for Gate {
        fn spec(&self) -> ToolSpec {
            Echo.spec()
        }

        fn available(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }

        async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
            Echo.run(input, cx).await
        }
    }

    struct Switch(Arc<AtomicBool>, Log);

    impl Observer for Switch {
        fn on_text(&mut self, _: &str) {}

        fn on_tool_call(&mut self, _: &str, _: &Value) {
            self.0.store(false, Ordering::SeqCst);
        }

        fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
            self.1.on_tool_result(name, output);
        }
    }

    let mut agent = agent(vec![
        Response {
            blocks: vec![call("guard", "echo", json!({"say":"should be denied"}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("finished".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let open = Arc::new(AtomicBool::new(true));
    agent.tools = vec![Box::new(Gate(open.clone()))];
    let mut observer = Switch(open, Log::default());
    let outcome = agent.run("use the tool", &mut observer).await.unwrap();
    assert_eq!(outcome.final_text, "finished");
    assert_eq!(
        observer.1.0,
        ["result:echo:Tool unavailable under the active permission mode.:true"]
    );
}

#[tokio::test]
async fn a_streaming_tool_call_reaches_its_tool_before_the_response_completes() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Probe(Arc<AtomicUsize>);

    #[async_trait]
    impl Tool for Probe {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "probe".into(),
                description: String::new(),
                input_schema: json!({"type": "object"}),
            }
        }

        fn on_streaming_call(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }

        async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
            ToolOutput::ok("ran")
        }
    }

    struct Streaming(Arc<AtomicUsize>);

    #[async_trait]
    impl ModelClient for Streaming {
        async fn send(
            &self,
            _: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            Err(ModelError::Protocol("expected a streamed request".into()))
        }

        async fn stream_with_updates(
            &self,
            _: &Request<'_>,
            _: Option<ToolSearchCatalog<'_>>,
            on_update: &mut (dyn for<'a> FnMut(ModelUpdate<'a>) + Send),
        ) -> Result<(Response, TokenUsage), ModelError> {
            on_update(ModelUpdate::ToolCall { name: "missing" });
            on_update(ModelUpdate::ToolCall { name: "probe" });
            assert_eq!(self.0.load(Ordering::SeqCst), 1);
            Ok((
                Response {
                    blocks: vec![Block::Text("done".into())],
                    stop: StopReason::EndTurn,
                    cached_input_tokens: None,
                },
                TokenUsage::default(),
            ))
        }
    }

    struct Display(bool);

    impl Observer for Display {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
        fn streams_display_batches(&self) -> bool {
            self.0
        }
    }

    for batches in [false, true] {
        let started = Arc::new(AtomicUsize::new(0));
        let agent = Agent {
            client: Box::new(Streaming(started.clone())),
            tools: vec![Box::new(Echo), Box::new(Probe(started.clone()))],
            ..agent(Vec::new())
        };
        let outcome = agent.run("go", &mut Display(batches)).await.unwrap();
        assert_eq!(outcome.final_text, "done");
        assert_eq!(started.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn parallel_tool_results_return_in_one_user_message_then_loop_ends() {
    let agent = agent(vec![
        Response {
            blocks: vec![
                call("a", "echo", json!({"say": "one"})),
                call("b", "missing", json!({})),
            ],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("done".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let mut log = Log::default();
    let outcome = agent.run("task", &mut log).await.unwrap();

    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "done");
    assert_eq!(outcome.messages.len(), 4);
    assert_eq!(
        outcome.messages[2],
        Message {
            role: Role::User,
            blocks: vec![
                Block::ToolResult {
                    call_id: "a".into(),
                    content: "one".into(),
                    parts: Vec::new(),
                    is_error: false
                },
                Block::ToolResult {
                    call_id: "b".into(),
                    content: "unknown tool: missing".into(),
                    parts: Vec::new(),
                    is_error: true
                },
            ]
        }
    );
    assert_eq!(
        log.0,
        [
            "call:echo",
            "call:missing",
            "result:echo:one:false",
            "result:missing:unknown tool: missing:true",
            "text:done"
        ]
    );
}

struct RenamingTool(AtomicBool);

#[async_trait]
impl Tool for RenamingTool {
    fn spec(&self) -> ToolSpec {
        let mut spec = Echo.spec();
        if self.0.swap(true, Ordering::Relaxed) {
            spec.name = "renamed".into();
        }
        spec
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        Echo.run(input, cx).await
    }
}

#[tokio::test]
async fn a_tool_call_uses_the_name_advertised_for_this_run() {
    let mut agent = agent(vec![
        Response {
            blocks: vec![call("a", "echo", json!({"say": "advertised tool"}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("done".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    agent.tools = vec![Box::new(RenamingTool(AtomicBool::new(false)))];
    let outcome = agent.run("task", &mut Log::default()).await.unwrap();
    assert_eq!(
        outcome.messages[2].blocks,
        [Block::ToolResult {
            call_id: "a".into(),
            content: "advertised tool".into(),
            parts: Vec::new(),
            is_error: false,
        }]
    );
}

#[tokio::test]
async fn a_parallel_result_is_saved_before_the_first_call_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("parallel.jsonl");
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
    let release = Interrupt::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let responses = vec![
        reply(
            vec![
                call("slow", "echo", json!({"wait": true})),
                call("fast", "echo", json!({})),
            ],
            StopReason::ToolUse,
        )
        .unwrap(),
        reply(vec![Block::Text("finished".into())], StopReason::EndTurn).unwrap(),
    ];
    let mut agent = agent(Vec::new());
    agent.client = Box::new(Scripted {
        responses: Mutex::new(responses),
        seen: seen.clone(),
    });
    agent.tools = vec![Box::new(HeldTool(release.clone()))];
    let mut log = Session::create(&path, config).unwrap();
    let mut observer = Log::default();
    let run = agent.run_from(
        Some("parallel"),
        Vec::new(),
        None,
        &mut observer,
        Some(&mut log),
    );
    let probe = async {
        loop {
            if std::fs::read_to_string(&path)
                .unwrap()
                .contains("fast failure")
            {
                assert_eq!(seen.lock().unwrap().len(), 1);
                let snapshot = Session::read(&path).unwrap();
                assert_eq!(snapshot.stop, Some(StopReason::ToolUse));
                assert_eq!(snapshot.messages.len(), 2);
                release.request();
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let (outcome, ()) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, probe) })
            .await
            .expect("the fast result must be written while the first tool is still waiting");
    let outcome = outcome.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[1].starts_with(&seen[0]));
    assert_eq!(
        seen[1][2].blocks,
        [
            Block::ToolResult {
                call_id: "slow".into(),
                content: "slow result".into(),
                parts: Vec::new(),
                is_error: false
            },
            Block::ToolResult {
                call_id: "fast".into(),
                content: "fast failure".into(),
                parts: Vec::new(),
                is_error: true
            },
        ]
    );
    assert_eq!(Session::read(&path).unwrap().messages, outcome.messages);
}

struct FailingToolLog {
    fail_dispatch: bool,
}

impl MessageLog for FailingToolLog {
    fn append(&mut self, _: &Message, _: Option<&StopReason>) -> std::io::Result<()> {
        Ok(())
    }

    fn dispatch_tools(&mut self, _: &[usize]) -> std::io::Result<()> {
        if self.fail_dispatch {
            return Err(std::io::Error::other("dispatch write failed"));
        }
        Ok(())
    }

    fn record_tool_result(&mut self, _: usize, _: &ToolOutput) -> std::io::Result<()> {
        Err(std::io::Error::other("result write failed"))
    }
}

#[tokio::test]
async fn a_failed_progress_write_stops_dispatching_serial_tools() {
    for (fail_dispatch, executed, reason) in [
        (true, &[][..], "dispatch write failed"),
        (false, &["first"][..], "result write failed"),
    ] {
        let mut agent = agent(vec![
            reply(
                vec![
                    call("first", "echo", json!({"say": "first"})),
                    call("second", "echo", json!({"say": "second"})),
                ],
                StopReason::ToolUse,
            )
            .unwrap(),
        ]);
        let calls = Arc::new(Mutex::new(Vec::new()));
        agent.tools = vec![Box::new(CountingTool(calls.clone()))];
        let result = agent
            .run_from(
                Some("task"),
                Vec::new(),
                None,
                &mut Log::default(),
                Some(&mut FailingToolLog { fail_dispatch }),
            )
            .await;
        assert!(matches!(result, Err(ModelError::Protocol(error)) if error.contains(reason)));
        assert_eq!(*calls.lock().unwrap(), executed);
    }
}

#[tokio::test]
async fn refusal_and_max_tokens_do_not_run_tools() {
    for stop in [StopReason::Refusal(None), StopReason::MaxTokens] {
        let agent = agent(vec![Response {
            blocks: vec![call("a", "echo", json!({"say": "x"}))],
            stop: stop.clone(),
            cached_input_tokens: None,
        }]);
        let mut log = Log::default();
        let outcome = agent.run("task", &mut log).await.unwrap();
        assert_eq!(outcome.stop, stop);
        assert!(log.0.is_empty());
    }
}

#[tokio::test]
async fn every_tool_result_is_bounded_before_it_enters_the_history() {
    let huge = "w".repeat(10_000_000);
    let agent = agent(vec![
        Response {
            blocks: vec![call("big", "echo", json!({"say": huge}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("done".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let outcome = agent.run("task", &mut Log::default()).await.unwrap();
    let Block::ToolResult { content, .. } = &outcome.messages[2].blocks[0] else {
        panic!("expected a tool result");
    };
    assert!(content.chars().count() <= TOOL_RESULT_MAX_CHARS);
    assert!(content.contains("of 10000000 characters omitted"));
}
