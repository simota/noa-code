use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use noa_code_core::{
    ApprovedPlan, Block, Message, ModelClient, ModelError, PlanUpdate, Provider, Request, Response,
    Role, StopReason, TokenUsage, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use super::support::{Echo, Log, Scripted, agent, call, flaky, report_blocks};
use crate::*;

#[tokio::test]
async fn automatic_compaction_is_committed_with_the_reply_and_not_repeated_on_replay() {
    let mut journal = SessionJournal::default();
    let previous_usage = TokenUsage {
        input_tokens: Some(130_000),
        output_tokens: Some(350),
        ..TokenUsage::default()
    };
    let original = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Earlier question".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Earlier answer".into())],
        },
    ];
    journal.append(&original[0], None).unwrap();
    journal
        .record_model_reply(&original[1], &StopReason::EndTurn, previous_usage, None)
        .unwrap();
    let summary = Block::Opaque {
        provider: Provider::Anthropic,
        raw: json!({"type":"compaction","content":"Provider summary"}),
    };
    let compacting_agent = agent(vec![
        Response {
            blocks: vec![
                summary.clone(),
                call("check", "echo", json!({"say":"checked"})),
            ],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("Done.".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    let mut observer = Log::default();
    let outcome = compacting_agent
        .run_from(
            Some("Next question"),
            original.to_vec(),
            Some(StopReason::EndTurn),
            &mut observer,
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(
        observer.0,
        [
            "compact:Some(130350)",
            "compact-summary:Provider summary",
            "call:echo",
            "result:echo:checked:false",
            "text:Done."
        ]
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auto.jsonl");
    let config = SessionConfig {
        cwd: dir.path().into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "high".into(),
        permissions: "default".into(),
        compaction: true,
        system: "s".into(),
        agent: None,
    };
    journal.save(&path, &config, &outcome.messages).unwrap();
    drop(journal);
    let transcript = std::fs::read_to_string(&path).unwrap();
    let records: Vec<Value> = transcript
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        records[4]["compact_boundary"],
        json!({"trigger":"auto","pre_tokens":130350})
    );
    assert_eq!(records[4]["tracked_tool_batch"], true);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, outcome.messages);
    assert!(saved.context.usage.is_none());
    assert_eq!(saved.messages[3].blocks[0], summary);
    let continued = agent(vec![Response {
        blocks: vec![Block::Text("Continued.".into())],
        stop: StopReason::EndTurn,
        cached_input_tokens: None,
    }]);
    let mut observer = Log::default();
    continued
        .run_from(
            Some("Follow up"),
            saved.messages,
            saved.stop,
            &mut observer,
            None,
        )
        .await
        .unwrap();
    assert_eq!(observer.0, ["text:Continued."]);
}

#[tokio::test]
async fn approved_auto_compaction_leaves_the_pending_prompt_replayable() {
    struct LocalCompactionClient {
        scripted: Arc<Scripted>,
        server_compaction: bool,
    }

    #[async_trait]
    impl ModelClient for LocalCompactionClient {
        fn client_for_local_compaction(&self) -> Option<noa_code_core::LocalCompaction> {
            self.server_compaction.then(|| {
                let client = Self {
                    scripted: self.scripted.clone(),
                    server_compaction: false,
                };
                noa_code_core::LocalCompaction {
                    trigger: Some(100_000),
                    client: Box::new(client),
                }
            })
        }

        async fn count_input_tokens(&self, _: &Request<'_>) -> Result<Option<u64>, ModelError> {
            Ok(Some(120_000))
        }

        async fn send(
            &self,
            request: &Request<'_>,
            on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            assert!(!self.server_compaction);
            self.scripted.send(request, on_text).await
        }
    }

    #[derive(Default)]
    struct PauseAfterCompaction {
        log: Log,
        interrupt: Interrupt,
    }

    impl Observer for PauseAfterCompaction {
        fn on_text(&mut self, text: &str) {
            self.log.on_text(text);
        }
        fn on_tool_call(&mut self, name: &str, input: &Value) {
            self.log.on_tool_call(name, input);
        }
        fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
            self.log.on_tool_result(name, output);
        }
        fn handles_auto_compaction(&self) -> bool {
            true
        }
        fn interrupt(&self) -> Option<Interrupt> {
            Some(self.interrupt.clone())
        }
        fn before_auto_compaction<'a>(
            &'a mut self,
            _: Option<&'a Interrupt>,
        ) -> BoxFuture<'a, Option<String>> {
            Box::pin(async { Some("Preserve the approved design".into()) })
        }
        fn after_auto_compaction<'a>(
            &'a mut self,
            summary: &'a str,
            _: Option<&'a Interrupt>,
        ) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                assert_eq!(summary, "An automatic summary.");
                self.interrupt.request();
            })
        }
    }

    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("resume.jsonl");
    let config = SessionConfig {
        cwd: temporary.path().into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "high".into(),
        permissions: "default".into(),
        compaction: true,
        system: "fixture".into(),
        agent: None,
    };
    let original = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Earlier question".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Earlier answer".into())],
        },
    ];
    let session = Session::save(&path, config, &original, Some(&StopReason::EndTurn)).unwrap();
    let prefix = std::fs::read(&path).unwrap();
    let mut journal = session.into_journal();

    let mut agent = agent(Vec::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let client = Arc::new(Scripted {
        seen: seen.clone(),
        responses: Mutex::new(
            ["An automatic summary.", "Continued."]
                .map(|text| Response {
                    blocks: vec![Block::Text(text.into())],
                    stop: StopReason::EndTurn,
                    cached_input_tokens: None,
                })
                .to_vec(),
        ),
    });
    agent.client = Box::new(LocalCompactionClient {
        server_compaction: true,
        scripted: client.clone(),
    });
    let outcome = agent
        .run_from(
            Some("Continue with the pending task."),
            original.clone(),
            Some(StopReason::EndTurn),
            &mut PauseAfterCompaction::default(),
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::Interrupted);
    drop(journal);
    assert!(std::fs::read(&path).unwrap().starts_with(&prefix));

    let mut resumed = Session::open(&path).unwrap();
    assert_eq!(resumed.stop, Some(StopReason::Continue));
    assert_eq!(&resumed.messages[..2], &original);
    let messages = std::mem::take(&mut resumed.messages);
    let stop = resumed.stop.take();
    let mut journal = resumed.into_journal();
    agent.client = Box::new(LocalCompactionClient {
        server_compaction: false,
        scripted: client,
    });
    let outcome = agent
        .run_from(
            None,
            messages,
            stop,
            &mut Log::default(),
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "Continued.");
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    let summary_input: Value =
        serde_json::from_str(&response_text(&requests[0][0].blocks)).unwrap();
    assert_eq!(summary_input["focus"], "Preserve the approved design");
    assert_eq!(requests[1].len(), 2);
    assert!(response_text(&requests[1][0].blocks).ends_with("An automatic summary."));
    assert_eq!(
        response_text(&requests[1][1].blocks),
        "Continue with the pending task."
    );
}

#[tokio::test]
async fn approving_a_plan_with_context_reset_sends_only_the_plan_and_preserves_history() {
    struct Approve;

    #[async_trait]
    impl Tool for Approve {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "approve".into(),
                ..Echo.spec()
            }
        }

        async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
            ToolOutput {
                plan_update: Some(Box::new(PlanUpdate::Reset(Box::new(ApprovedPlan {
                    text: "Write the approved file.".into(),
                    permission_mode: "acceptEdits".into(),
                })))),
                ..ToolOutput::ok("Plan approved")
            }
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let config = SessionConfig {
        cwd: dir.path().into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "high".into(),
        permissions: "plan".into(),
        compaction: false,
        system: "fixture".into(),
        agent: None,
    };
    let mut session = Session::create(&path, config).unwrap();
    let header = std::fs::read(&path).unwrap();
    let seen = Arc::default();
    let mut agent = agent(Vec::new());
    agent.client = Box::new(Scripted {
        responses: Mutex::new(vec![
            Response {
                blocks: vec![
                    Block::Text("planning notes".into()),
                    call("plan", "approve", json!({})),
                ],
                stop: StopReason::ToolUse,
                cached_input_tokens: None,
            },
            Response {
                blocks: vec![Block::Text("implementation done".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            },
        ]),
        seen: Arc::clone(&seen),
    });
    agent.tools = vec![Box::new(Approve)];
    let outcome = agent
        .run_from(
            Some("planning task"),
            Vec::new(),
            None,
            &mut Log::default(),
            Some(&mut session),
        )
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::EndTurn);
    let requests = seen.lock().unwrap();
    assert_eq!(requests[1].len(), 1);
    assert_eq!(requests[1][0].role, Role::User);
    let text = response_text(&requests[1][0].blocks);
    assert!(text.ends_with("Write the approved file."));
    assert!(!text.contains("planning task") && !text.contains("planning notes"));
    drop(session);
    assert!(std::fs::read(&path).unwrap().starts_with(&header));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.messages, outcome.messages);
    assert_eq!(saved.config.permissions, "acceptEdits");
    assert_eq!(saved.context.compaction.unwrap().after(), 3);
}

#[tokio::test]
async fn compacted_request_context_only_contains_the_summary_and_later_messages() {
    let mut agent = agent(Vec::new());
    let seen = Arc::default();
    agent.client = Box::new(Scripted {
        responses: Mutex::new(vec![Response {
            blocks: vec![Block::Text("new reply".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        }]),
        seen: Arc::clone(&seen),
    });
    let earlier = vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text("old task".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: report_blocks(),
        },
    ];
    let mut journal = SessionJournal::default();
    journal
        .compact(earlier.len(), "old work summarized".into())
        .unwrap();
    let result = agent
        .run_from(
            Some("new task"),
            earlier.clone(),
            Some(StopReason::EndTurn),
            &mut Log::default(),
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(&result.messages[..earlier.len()], earlier.as_slice());
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].len(), 2);
    assert!(response_text(&requests[0][0].blocks).contains("old work summarized"));
    assert_eq!(requests[0][1].blocks, [Block::Text("new task".into())]);
}

#[tokio::test]
async fn compaction_reports_usage_for_a_rejected_model_response() {
    let (mut compacting_agent, _) = flaky(vec![Ok(Response {
        blocks: Vec::new(),
        stop: StopReason::ToolUse,
        cached_input_tokens: Some(200),
    })]);
    compacting_agent.client = Box::new(PlanningClient::new(
        FallbackModel {
            model: "sonnet".into(),
            client: compacting_agent.client,
        },
        Some(FallbackModel {
            model: "opus".into(),
            client: agent(Vec::new()).client,
        }),
        || false,
    ));
    let mut usage = None;
    let error = compacting_agent
        .summarize_context_metered("", "", &[], "", &mut Log::default(), &mut usage)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("without a tool_use block"));
    let usage = usage.unwrap();
    assert_eq!(usage.tokens.cache_read_input_tokens, Some(200));
    assert_eq!(usage.model.as_deref(), Some("sonnet"));
    assert!(usage.api_duration_ms.is_some());
}
