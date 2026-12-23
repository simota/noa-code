use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use noa_code_core::{
    Block, Message, Response, Role, StopReason, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use super::support::{Echo, Log, agent, call, flaky, reply};
use crate::*;

#[tokio::test]
async fn end_conversation_records_a_lock_and_stops_model_requests() {
    struct RejectPreToolUse;

    impl Observer for RejectPreToolUse {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}

        fn tool_interceptor(&self) -> Option<&dyn ToolInterceptor> {
            Some(self)
        }
    }

    impl ToolInterceptor for RejectPreToolUse {
        fn prepare<'a>(
            &'a self,
            _: ToolInvocation<'a>,
            _: Option<&'a Interrupt>,
        ) -> BoxFuture<'a, ToolPreparation> {
            panic!("EndConversation must skip PreToolUse");
        }

        fn complete<'a>(
            &'a self,
            _: ToolInvocation<'a>,
            _: &'a ToolOutput,
            _: Duration,
            _: Option<&'a Interrupt>,
        ) -> BoxFuture<'a, ToolFeedback> {
            panic!("EndConversation must skip PostToolUse");
        }
    }
    let mut agent = agent(vec![
        Response {
            blocks: vec![Block::ToolCall {
                id: "end".into(),
                name: "EndConversation".into(),
                input: json!({}),
            }],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("Unexpected continuation".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let close = EndConversation::default();
    close.set_enabled(true);
    agent.tools.push(Box::new(close));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let config = SessionConfig {
        cwd: dir.path().to_owned(),
        provider: "anthropic".into(),
        model: "claude-opus-4-8".into(),
        effort: "high".into(),
        permissions: "default".into(),
        compaction: true,
        system: "s".into(),
        agent: None,
    };
    let mut journal = SessionJournal::default();
    let outcome = agent
        .run_from(
            Some("Confirmed. End the conversation."),
            Vec::new(),
            None,
            &mut RejectPreToolUse,
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::Other("conversation_ended".into()));
    assert_eq!(outcome.messages.len(), 3);
    journal.save(&path, &config, &outcome.messages).unwrap();
    drop(journal);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.stop, Some(outcome.stop.clone()));
    assert_eq!(saved.messages, outcome.messages);
    let reopened = agent
        .run_from(
            Some("Continue anyway."),
            saved.messages,
            saved.stop,
            &mut Log::default(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reopened.stop, outcome.stop);
    assert_eq!(reopened.messages, outcome.messages);
}

#[tokio::test]
async fn background_results_are_appended_after_their_launch_result() {
    #[derive(Default)]
    struct Notice {
        pending: Option<String>,
        position: Option<SessionLogPosition>,
        recorded: bool,
    }

    impl Observer for Notice {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {
            self.pending = Some("Background task completed.".into());
        }
        fn take_background_notifications(&mut self) -> Vec<String> {
            self.pending.take().into_iter().collect()
        }
        fn before_background_notifications_recorded(
            &mut self,
            _: &Message,
            log: &dyn MessageLog,
        ) -> std::io::Result<()> {
            let position = log.session_log_position()?.expect("file-backed journal");
            assert!(!position.contains_turn_context(|text| text == "Background task completed.")?);
            self.position = Some(position);
            Ok(())
        }
        fn background_notifications_recorded(&mut self, _: &Message) {
            let position = self.position.take().expect("position before append");
            assert!(
                position
                    .contains_turn_context(|text| text == "Background task completed.")
                    .unwrap()
            );
            self.recorded = true;
        }
    }

    let agent = agent(vec![
        Response {
            blocks: vec![call("launch", "echo", json!({"say":"Started"}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("Finished.".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let workspace = tempfile::tempdir().unwrap();
    let mut journal = Session::create(
        &workspace.path().join("session.jsonl"),
        SessionConfig {
            cwd: workspace.path().to_owned(),
            provider: "anthropic".into(),
            model: "fixture".into(),
            effort: "medium".into(),
            permissions: "default".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    journal.set_next_task_with_model(
        Some(TaskInput {
            text: "Run a task".into(),
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: Some("xhigh".into()),
            invoked_skills: Vec::new(),
        }),
        Some("claude-sonnet-5-5".into()),
    );
    let mut observer = Notice::default();
    let outcome = agent
        .run_from(
            Some("Run a task"),
            Vec::new(),
            None,
            &mut observer,
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert!(observer.recorded);
    assert!(
        matches!(&outcome.messages[2].blocks[0], Block::ToolResult{call_id, ..} if call_id == "launch")
    );
    assert_eq!(
        outcome.messages[3],
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Background task completed.".into())],
        }
    );
    assert_eq!(outcome.final_text, "Finished.");
    assert_eq!(journal.turn_model(), Some("claude-sonnet-5-5"));
    assert_eq!(journal.turn_effort().as_deref(), Some("xhigh"));
}

#[tokio::test]
async fn observer_receives_committed_messages_between_their_model_and_tool_events() {
    #[derive(Default)]
    struct Messages(Vec<&'static str>);

    impl Observer for Messages {
        fn on_text(&mut self, _: &str) {
            self.0.push("text");
        }

        fn on_tool_call(&mut self, _: &str, _: &Value) {
            self.0.push("tool call");
        }

        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {
            self.0.push("tool result");
        }

        fn on_model_request(&mut self) {
            self.0.push("request");
        }

        fn on_model_attempt(&mut self, _: Duration) {
            self.0.push("attempt complete");
        }

        fn on_message(&mut self, message: &Message, _: Option<&StopReason>) {
            self.0.push(match message.role {
                Role::Assistant => "assistant message",
                Role::User => "user message",
            });
        }
    }

    let agent = agent(vec![
        Response {
            blocks: vec![call("one", "echo", json!({"say": "checked"}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("Done.".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let mut observer = Messages::default();
    let outcome = agent.run("task", &mut observer).await.unwrap();
    assert_eq!(outcome.final_text, "Done.");
    assert_eq!(
        observer.0,
        [
            "request",
            "attempt complete",
            "assistant message",
            "tool call",
            "tool result",
            "user message",
            "request",
            "text",
            "attempt complete",
            "assistant message",
        ]
    );
}

#[tokio::test]
async fn skip_deferred_tool_resume_skips_pending_deferred_call_on_resume() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct SkipDeferredObserver;
    impl Observer for SkipDeferredObserver {
        fn on_text(&mut self, _text: &str) {}
        fn on_tool_call(&mut self, _name: &str, _input: &Value) {}
        fn on_tool_result(&mut self, _name: &str, _output: &ToolOutput) {}
        fn skip_deferred_tool_resume(&self) -> bool {
            true
        }
    }
    struct CountingTool(Arc<AtomicUsize>);
    #[async_trait]
    impl Tool for CountingTool {
        fn spec(&self) -> ToolSpec {
            Echo.spec()
        }
        async fn run(&self, _input: Value, _cx: &ToolContext) -> ToolOutput {
            self.0.fetch_add(1, Ordering::SeqCst);
            ToolOutput::ok("ran")
        }
    }

    let runs = Arc::new(AtomicUsize::new(0));
    let (mut agent, _) = flaky(vec![reply(
        vec![Block::Text("resumed without running deferred tool".into())],
        StopReason::EndTurn,
    )]);
    agent.tools = vec![Box::new(CountingTool(runs.clone()))];
    let history = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("first".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::ToolCall {
                id: "call-defer-1".into(),
                name: "echo".into(),
                input: json!({"text":"hi"}),
            }],
        },
    ];
    let outcome = agent
        .run_from(
            None,
            history,
            Some(StopReason::Other(TOOL_DEFERRED.into())),
            &mut SkipDeferredObserver,
            None,
        )
        .await
        .unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 0);
    assert_eq!(outcome.stop, StopReason::EndTurn);
    assert_eq!(outcome.final_text, "resumed without running deferred tool");
}
