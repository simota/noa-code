use std::sync::Arc;

use async_trait::async_trait;
use noa_code_core::{
    Block, ModelClient, ModelError, Provider, Response, StopReason, Tool, ToolContext, ToolOutput,
    ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use super::support::{Echo, Log, agent, call, flaky, overloaded, reply};
use crate::*;

#[tokio::test]
async fn leaving_plan_mode_restarts_the_primary_model_even_after_an_opus_fallback() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Approve(Arc<AtomicBool>);

    #[async_trait]
    impl Tool for Approve {
        fn spec(&self) -> ToolSpec {
            Echo.spec()
        }

        async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
            self.0.store(false, Ordering::SeqCst);
            ToolOutput::ok("plan approved")
        }
    }

    let planning = Arc::new(AtomicBool::new(true));
    let (execution, execution_seen) = flaky(vec![reply(
        vec![Block::Text("implemented".into())],
        StopReason::EndTurn,
    )]);
    let (opus, opus_seen) = flaky(vec![overloaded()]);
    let (haiku, haiku_seen) = flaky(vec![reply(
        vec![call("approve", "echo", json!({}))],
        StopReason::ToolUse,
    )]);
    let mut main = agent(Vec::new());
    let mode = planning.clone();
    main.client = Box::new(PlanningClient::new(
        FallbackModel {
            model: "sonnet".into(),
            client: execution.client,
        },
        Some(FallbackModel {
            model: "opus".into(),
            client: opus.client,
        }),
        move || mode.load(Ordering::SeqCst),
    ));
    main.fallback = Some(FallbackChain {
        primary: "opusplan".into(),
        refusal: Vec::new(),
        alternatives: vec![
            FallbackModel {
                model: "opus".into(),
                client: agent(Vec::new()).client,
            },
            FallbackModel {
                model: "haiku".into(),
                client: haiku.client,
            },
        ],
        access: None,
    });
    main.tools = vec![Box::new(Approve(planning))];
    let mut observer = Log::default();
    let mut journal = SessionJournal::default();
    let outcome = main
        .run_from(
            Some("plan and implement"),
            Vec::new(),
            None,
            &mut observer,
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "implemented");
    let usage = &journal.context().recorded_usage;
    assert_eq!(
        usage
            .iter()
            .map(|reply| reply.model.as_deref())
            .collect::<Vec<_>>(),
        [Some("haiku"), Some("sonnet")]
    );
    assert!(usage.iter().all(|reply| reply.api_duration_ms.is_some()));
    assert_eq!(
        opus_seen.lock().unwrap().as_slice(),
        haiku_seen.lock().unwrap().as_slice()
    );
    let execution = execution_seen.lock().unwrap();
    assert_eq!(&execution[0], &outcome.messages[..3]);
    assert_eq!(
        observer.0,
        [
            "primary:opus",
            "text:partial ",
            "fallback:opus:haiku",
            "text:partial ",
            "call:echo",
            "result:echo:plan approved:false",
            "primary:sonnet",
            "text:partial "
        ]
    );
}

#[tokio::test]
async fn a_new_request_selection_replaces_the_previous_fallback_chain_after_a_tool_call() {
    struct ChangeModel {
        next: Arc<RequestModels>,
        applied: bool,
    }

    impl Observer for ChangeModel {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {
            self.applied = true;
        }
        fn request_models(&self) -> Option<Arc<RequestModels>> {
            self.applied.then(|| self.next.clone())
        }
    }

    let label = |client: Box<dyn ModelClient>| {
        Box::new(PlanningClient::new(
            FallbackModel {
                model: "primary".into(),
                client,
            },
            None,
            || false,
        ))
    };
    for model_version in [1, 0] {
        let (mut main, _) = flaky(vec![overloaded()]);
        main.client = label(main.client);
        let (fallback, _) = flaky(vec![reply(
            vec![call("echo", "echo", json!({"say":"retained"}))],
            StopReason::ToolUse,
        )]);
        main.fallback = Some(FallbackChain {
            primary: "primary".into(),
            refusal: Vec::new(),
            alternatives: vec![FallbackModel {
                model: "old-fallback".into(),
                client: fallback.client,
            }],
            access: None,
        });
        let (replacement, seen) = flaky(vec![reply(
            vec![Block::Text("new client".into())],
            StopReason::EndTurn,
        )]);
        let (client, alternatives, final_model) = if model_version == 0 {
            let (unused, _) = flaky(vec![]);
            (
                label(unused.client),
                vec![FallbackModel {
                    model: "old-fallback".into(),
                    client: replacement.client,
                }],
                "old-fallback",
            )
        } else {
            (label(replacement.client), vec![], "primary")
        };
        let mut observer = ChangeModel {
            next: Arc::new(RequestModels {
                client,
                model_version,
                fallback: Some(FallbackChain {
                    primary: "primary".into(),
                    refusal: Vec::new(),
                    alternatives,
                    access: None,
                }),
            }),
            applied: false,
        };
        let mut journal = SessionJournal::default();
        let outcome = main
            .run_from(
                Some("task"),
                vec![],
                None,
                &mut observer,
                Some(&mut journal),
            )
            .await
            .unwrap();
        assert_eq!(outcome.final_text, "new client");
        assert_eq!(seen.lock().unwrap()[0], outcome.messages[..3]);
        assert_eq!(
            journal
                .context()
                .recorded_usage
                .iter()
                .map(|usage| usage.model.as_deref())
                .collect::<Vec<_>>(),
            [Some("old-fallback"), Some(final_model)]
        );
    }
}

#[tokio::test]
async fn a_flagged_refusal_resends_the_same_request_to_its_category_fallback() {
    struct Flagged {
        log: Log,
        allow: bool,
    }

    impl Observer for Flagged {
        fn on_text(&mut self, text: &str) {
            self.log.on_text(text);
        }
        fn on_tool_call(&mut self, name: &str, input: &Value) {
            self.log.on_tool_call(name, input);
        }
        fn on_tool_result(&mut self, name: &str, output: &ToolOutput) {
            self.log.on_tool_result(name, output);
        }
        fn switch_on_refusal(&mut self, from: &str, to: &str) -> bool {
            self.log.0.push(format!("refusal:{from}:{to}"));
            self.allow
        }
    }

    for (category, allow, switched) in [
        ("cyber", true, true),
        ("cyber", false, false),
        ("bio", true, false),
    ] {
        let (mut main, primary_seen) = flaky(vec![reply(
            vec![Block::Text("declined".into())],
            StopReason::Refusal(Some(category.into())),
        )]);
        let (cyber, cyber_seen) = flaky(vec![reply(
            vec![Block::Text("answered".into())],
            StopReason::EndTurn,
        )]);
        main.fallback = Some(FallbackChain {
            primary: "claude-opus-5-5".into(),
            access: None,
            alternatives: Vec::new(),
            refusal: vec![RefusalFallback {
                from: "claude-opus-5-5".into(),
                category: "cyber".into(),
                fallback: FallbackModel {
                    model: "claude-opus-4-8".into(),
                    client: cyber.client,
                },
            }],
        });
        let mut observer = Flagged {
            log: Log::default(),
            allow,
        };
        let outcome = main.run("task", &mut observer).await.unwrap();
        let cyber_seen = cyber_seen.lock().unwrap();
        if switched {
            assert_eq!(outcome.final_text, "answered");
            assert_eq!(outcome.stop, StopReason::EndTurn);
            assert_eq!(
                cyber_seen.as_slice(),
                primary_seen.lock().unwrap().as_slice()
            );
            assert!(
                outcome
                    .messages
                    .iter()
                    .all(|message| !message.blocks.contains(&Block::Text("declined".into())))
            );
        } else {
            assert_eq!(outcome.stop, StopReason::Refusal(Some(category.into())));
            assert!(cyber_seen.is_empty());
        }
        let asked = observer
            .log
            .0
            .iter()
            .filter(|event| event.starts_with("refusal:"))
            .collect::<Vec<_>>();
        if category == "cyber" {
            assert_eq!(asked, ["refusal:claude-opus-5-5:claude-opus-4-8"]);
        } else {
            assert!(asked.is_empty());
        }
    }
}

#[tokio::test]
async fn fallback_preserves_history_and_tool_results_until_the_next_user_turn() {
    let signed = |signature| Block::Opaque {
        provider: Provider::Anthropic,
        raw: json!({"type":"thinking","signature":signature}),
    };
    let (mut main, primary_seen) = flaky(vec![
        reply(
            vec![
                signed("primary"),
                call("one", "echo", json!({"say":"first"})),
            ],
            StopReason::ToolUse,
        ),
        overloaded(),
        reply(
            vec![Block::Text("primary again".into())],
            StopReason::EndTurn,
        ),
    ]);
    let (retired, retired_seen) = flaky(vec![Err(ModelError::Http {
        status: 404,
        body: json!({"error":{"type":"not_found_error","message":"model: retired"}}).to_string(),
        retry_after: None,
    })]);
    let (available, available_seen) = flaky(vec![
        reply(
            vec![
                signed("available"),
                call("two", "echo", json!({"say":"second"})),
            ],
            StopReason::ToolUse,
        ),
        reply(
            vec![Block::Text("finished on fallback".into())],
            StopReason::EndTurn,
        ),
    ]);
    main.fallback = Some(FallbackChain {
        primary: "primary".into(),
        refusal: Vec::new(),
        alternatives: vec![
            FallbackModel {
                model: "retired".into(),
                client: retired.client,
            },
            FallbackModel {
                model: "available".into(),
                client: available.client,
            },
        ],
        access: None,
    });
    let mut observer = Log::default();
    let first = main.run("task", &mut observer).await.unwrap();
    assert_eq!(first.final_text, "finished on fallback");
    assert_eq!(
        observer
            .0
            .iter()
            .filter(|event| event.starts_with("fallback:"))
            .collect::<Vec<_>>(),
        ["fallback:primary:retired", "fallback:retired:available"]
    );
    assert_eq!(
        observer
            .0
            .iter()
            .filter(|event| event.as_str() == "call:echo")
            .count(),
        2
    );
    let history = first.messages.clone();
    let later = main
        .run_from(
            Some("follow-up"),
            first.messages,
            Some(first.stop),
            &mut observer,
            None,
        )
        .await
        .unwrap();
    assert_eq!(later.final_text, "primary again");
    let primary = primary_seen.lock().unwrap();
    let retired = retired_seen.lock().unwrap();
    let available = available_seen.lock().unwrap();
    assert_eq!(primary.len(), 3);
    assert_eq!(retired.as_slice(), &primary[1..2]);
    assert_eq!(available.len(), 2);
    assert_eq!(available[0], primary[1]);
    assert_eq!(&available[1][..available[0].len()], &available[0]);
    assert_eq!(&primary[2][..history.len()], &history);
    assert_eq!(primary[2][1].blocks[0], signed("primary"));
    assert_eq!(primary[2][3].blocks[0], signed("available"));
}

fn bedrock_refusal() -> Result<Response, ModelError> {
    Err(ModelError::Http {
        status: 403,
        body: json!({"message":"You don't have access to the model with the specified model ID."})
            .to_string(),
        retry_after: None,
    })
}

#[tokio::test]
async fn access_fallback_switches_on_a_cloud_refusal_and_keeps_the_session_on_the_fallback() {
    let (mut main, primary_seen) = flaky(vec![bedrock_refusal()]);
    let (older, older_seen) = flaky(vec![
        reply(
            vec![Block::Text("older answer".into())],
            StopReason::EndTurn,
        ),
        reply(vec![Block::Text("older again".into())], StopReason::EndTurn),
    ]);
    main.fallback = Some(FallbackChain {
        primary: "us.anthropic.claude-opus-5-5".into(),
        refusal: Vec::new(),
        alternatives: vec![FallbackModel {
            model: "us.anthropic.claude-opus-5".into(),
            client: older.client,
        }],
        access: Some(AccessFallback::default()),
    });
    let mut observer = Log::default();
    let first = main.run("task", &mut observer).await.unwrap();
    assert_eq!(first.final_text, "older answer");
    let later = main
        .run_from(
            Some("follow-up"),
            first.messages,
            Some(first.stop),
            &mut observer,
            None,
        )
        .await
        .unwrap();
    assert_eq!(later.final_text, "older again");
    assert_eq!(primary_seen.lock().unwrap().len(), 1);
    assert_eq!(older_seen.lock().unwrap().len(), 2);
    let switches: Vec<_> = observer
        .0
        .iter()
        .filter(|event| {
            event.starts_with("access:")
                || event.starts_with("fallback:")
                || event.starts_with("primary:")
        })
        .collect();
    assert_eq!(
        switches,
        [
            "access:us.anthropic.claude-opus-5-5:us.anthropic.claude-opus-5",
            "primary:us.anthropic.claude-opus-5"
        ]
    );
}

#[tokio::test]
async fn classifier_refusals_and_access_refusals_take_their_own_fallbacks() {
    for classifier in [true, false] {
        let first = if classifier {
            reply(
                vec![Block::Text("declined".into())],
                StopReason::Refusal(Some("cyber".into())),
            )
        } else {
            bedrock_refusal()
        };
        let (mut main, _) = flaky(vec![first]);
        let (older, older_seen) = flaky(vec![reply(
            vec![Block::Text("older answer".into())],
            StopReason::EndTurn,
        )]);
        let (flagged, flagged_seen) = flaky(vec![reply(
            vec![Block::Text("flagged answer".into())],
            StopReason::EndTurn,
        )]);
        let access = AccessFallback::default();
        main.fallback = Some(FallbackChain {
            primary: "claude-opus-5-5".into(),
            alternatives: vec![FallbackModel {
                model: "claude-opus-5".into(),
                client: older.client,
            }],
            access: Some(access.clone()),
            refusal: vec![RefusalFallback {
                from: "claude-opus-5-5".into(),
                category: "cyber".into(),
                fallback: FallbackModel {
                    model: "claude-opus-4-8".into(),
                    client: flagged.client,
                },
            }],
        });
        let mut observer = Log::default();
        let outcome = main.run("task", &mut observer).await.unwrap();
        let switches: Vec<_> = observer
            .0
            .iter()
            .filter(|event| event.starts_with("access:") || event.starts_with("refusal:"))
            .collect();
        if classifier {
            assert_eq!(outcome.final_text, "flagged answer");
            assert_eq!(switches, ["refusal:claude-opus-5-5:claude-opus-4-8"]);
            assert!(older_seen.lock().unwrap().is_empty());
            assert!(!access.refused("claude-opus-5-5"));
        } else {
            assert_eq!(outcome.final_text, "older answer");
            assert_eq!(switches, ["access:claude-opus-5-5:claude-opus-5"]);
            assert!(flagged_seen.lock().unwrap().is_empty());
            assert!(access.refused("claude-opus-5-5"));
        }
    }
}

#[tokio::test]
async fn access_fallback_leaves_other_failures_to_the_primary_model() {
    let policy = || {
        Err(ModelError::Http {
            status: 403,
            body: json!({"type":"error","error":{"type":"permission_error","message":"denied"}})
                .to_string(),
            retry_after: None,
        })
    };
    let (mut main, _) = flaky(vec![policy()]);
    let (older, older_seen) = flaky(vec![reply(
        vec![Block::Text("unused".into())],
        StopReason::EndTurn,
    )]);
    main.fallback = Some(FallbackChain {
        primary: "claude-opus-5-5".into(),
        refusal: Vec::new(),
        alternatives: vec![FallbackModel {
            model: "claude-opus-5".into(),
            client: older.client,
        }],
        access: Some(AccessFallback::default()),
    });
    let mut observer = Log::default();
    let outcome = main.run("task", &mut observer).await.unwrap();
    assert!(matches!(&outcome.stop, StopReason::Failed(m) if m.starts_with("HTTP 403")));
    assert!(older_seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_configured_chain_switches_when_the_cloud_refuses_the_model() {
    let (mut main, _) = flaky(vec![Err(ModelError::Http {
            status: 404,
            body: json!({"error":{"code":404,"status":"NOT_FOUND","message":"Publisher Model claude-opus-5-5 was not found or your project does not have access to it."}})
                .to_string(),
            retry_after: None,
        })]);
    let (chosen, _) = flaky(vec![reply(
        vec![Block::Text("from the chain".into())],
        StopReason::EndTurn,
    )]);
    main.fallback = Some(FallbackChain {
        primary: "claude-opus-5-5".into(),
        refusal: Vec::new(),
        alternatives: vec![FallbackModel {
            model: "claude-sonnet-5-5".into(),
            client: chosen.client,
        }],
        access: None,
    });
    let mut observer = Log::default();
    let outcome = main.run("task", &mut observer).await.unwrap();
    assert_eq!(outcome.final_text, "from the chain");
    assert!(
        observer
            .0
            .contains(&"fallback:claude-opus-5-5:claude-sonnet-5-5".to_owned())
    );
}
