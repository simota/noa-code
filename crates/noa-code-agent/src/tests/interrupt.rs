use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex, atomic::Ordering};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{
    Block, ModelClient, ModelError, Request, Response, StopReason, Tool, ToolContext, ToolOutput,
    ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use super::support::{Echo, HeldTool, Scripted, agent, call, reply};
use crate::*;

struct InterruptingObserver(Interrupt);

impl Observer for InterruptingObserver {
    fn interrupt(&self) -> Option<Interrupt> {
        Some(self.0.clone())
    }
    fn on_text(&mut self, _: &str) {}
    fn on_tool_call(&mut self, _: &str, _: &Value) {}
    fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
}

struct InterruptingTool(Interrupt);

#[async_trait]
impl Tool for InterruptingTool {
    fn spec(&self) -> ToolSpec {
        Echo.spec()
    }
    fn requires_serial_execution(&self) -> bool {
        true
    }
    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        self.0.request();
        Echo.run(input, cx).await
    }
}

#[tokio::test]
async fn interrupt_preserves_finished_tool_results_and_skips_unstarted_calls() {
    let token = Interrupt::default();
    let mut agent = agent(vec![Response {
        blocks: vec![
            call("first", "echo", json!({"say": "already happened"})),
            call("next", "echo", json!({"say": "must not run"})),
        ],
        stop: StopReason::ToolUse,
        cached_input_tokens: None,
    }]);
    agent.tools = vec![Box::new(InterruptingTool(token.clone()))];
    let mut observer = InterruptingObserver(token);
    let result = agent.run("task", &mut observer).await.unwrap();
    assert_eq!(result.stop, StopReason::Interrupted);
    let results = &result.messages.last().unwrap().blocks;
    assert!(
        matches!(&results[0], Block::ToolResult {call_id, content, is_error: false, ..} if call_id == "first" && content == "already happened")
    );
    assert!(
        matches!(&results[1], Block::ToolResult {call_id, content, is_error: true, ..} if call_id == "next" && content.contains("skipped"))
    );
}

#[tokio::test]
async fn interrupt_can_release_a_pending_model_request() {
    let token = Interrupt::default();
    let request = token.clone();
    let task = tokio::spawn(async move { request.until(std::future::pending::<()>()).await });
    token.request();
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap(),
        None
    );
}

#[test]
fn an_interrupt_wakes_all_independent_tool_waiters() {
    use std::sync::atomic::AtomicUsize;
    use std::task::{Context, Wake, Waker};

    #[derive(Default)]
    struct Counter(AtomicUsize);

    impl Wake for Counter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let interrupt = Interrupt::default();
    let mut first = pin!(interrupt.until(std::future::pending::<()>()));
    let mut second = pin!(interrupt.until(std::future::pending::<()>()));
    let first_counter = Arc::new(Counter::default());
    let second_counter = Arc::new(Counter::default());
    let first_waker = Waker::from(first_counter.clone());
    let second_waker = Waker::from(second_counter.clone());
    let mut first_context = Context::from_waker(&first_waker);
    let mut second_context = Context::from_waker(&second_waker);
    assert_eq!(first.as_mut().poll(&mut first_context), Poll::Pending);
    assert_eq!(second.as_mut().poll(&mut second_context), Poll::Pending);
    interrupt.request();
    assert_eq!(first_counter.0.load(Ordering::Relaxed), 1);
    assert_eq!(second_counter.0.load(Ordering::Relaxed), 1);
    assert_eq!(first.as_mut().poll(&mut first_context), Poll::Ready(None));
    assert_eq!(second.as_mut().poll(&mut second_context), Poll::Ready(None));
}

struct PauseObserver(Interrupt);

impl Observer for PauseObserver {
    fn on_text(&mut self, _: &str) {}
    fn on_tool_call(&mut self, _: &str, _: &Value) {}
    fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}

    fn pause_at_model_request(&self) -> Option<Interrupt> {
        Some(self.0.clone())
    }
}

#[tokio::test]
async fn pausing_a_streaming_model_request_keeps_only_the_committed_messages() {
    struct Streaming(Interrupt);

    #[async_trait]
    impl ModelClient for Streaming {
        async fn send(
            &self,
            _: &Request<'_>,
            on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            on_text("uncommitted reply");
            self.0.request();
            std::future::pending().await
        }
    }

    let entered = Interrupt::default();
    let pause = Interrupt::default();
    let mut agent = agent(Vec::new());
    agent.client = Box::new(Streaming(entered.clone()));
    let mut observer = PauseObserver(pause.clone());
    let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(agent.run("original", &mut observer), async {
            entered.until(std::future::pending::<()>()).await;
            pause.request();
        })
    })
    .await
    .unwrap();
    let outcome = result.unwrap();
    assert_eq!(outcome.stop, StopReason::Continue);
    assert_eq!(outcome.messages.len(), 1);
    assert!(outcome.messages[0].has_user_input());
    assert!(outcome.final_text.is_empty());
}

#[tokio::test]
async fn pausing_after_a_tool_batch_resumes_the_saved_results_without_rerunning_calls() {
    struct QueuedPrompt(Option<String>);

    impl Observer for QueuedPrompt {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}

        fn take_queued_message(&mut self) -> Option<String> {
            self.0.take()
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("paused.jsonl");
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
    let pause = Interrupt::default();
    let release = Interrupt::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut agent = agent(Vec::new());
    agent.max_turns = 2;
    agent.client = Box::new(Scripted {
        responses: Mutex::new(vec![
            reply(
                vec![
                    call("slow", "echo", json!({"wait":true})),
                    call("fast", "echo", json!({})),
                ],
                StopReason::ToolUse,
            )
            .unwrap(),
            reply(vec![call("last", "echo", json!({}))], StopReason::ToolUse).unwrap(),
        ]),
        seen: seen.clone(),
    });
    agent.tools = vec![Box::new(HeldTool(release.clone()))];
    let mut journal = Session::create(&path, config).unwrap().into_journal();
    let mut observer = PauseObserver(pause.clone());
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(
            agent.run_from(
                Some("original"),
                Vec::new(),
                None,
                &mut observer,
                Some(&mut journal)
            ),
            async {
                loop {
                    if std::fs::read_to_string(&path)
                        .unwrap()
                        .contains("fast failure")
                    {
                        pause.request();
                        assert_eq!(
                            Session::read(&path).unwrap().stop,
                            Some(StopReason::ToolUse)
                        );
                        release.request();
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            }
        )
    })
    .await
    .unwrap();
    let outcome = outcome.unwrap();
    assert_eq!(outcome.stop, StopReason::Continue);
    assert_eq!(seen.lock().unwrap().len(), 1);
    drop(journal);
    let mut saved = Session::open(&path).unwrap();
    assert_eq!(saved.stop, Some(StopReason::Continue));
    assert_eq!(saved.paused_turn_requests(), Some(1));
    assert_eq!(saved.messages, outcome.messages);
    let messages = std::mem::take(&mut saved.messages);
    let stop = saved.stop.take();
    let followup = "queued in the foreground";
    let resumed = agent
        .run_from(
            None,
            messages.clone(),
            stop,
            &mut QueuedPrompt(Some(followup.into())),
            Some(&mut saved),
        )
        .await
        .unwrap();
    assert_eq!(
        resumed.stop,
        StopReason::Other("stopped after 2 turns".into())
    );
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], [messages[0].clone()]);
    assert_eq!(seen[1].len(), messages.len() + 1);
    assert_eq!(&seen[1][..messages.len()], messages);
    assert_eq!(response_text(&seen[1][messages.len()].blocks), followup);
    assert_eq!(
        resumed
            .messages
            .iter()
            .filter(|message| message.has_user_input())
            .count(),
        2
    );
}
