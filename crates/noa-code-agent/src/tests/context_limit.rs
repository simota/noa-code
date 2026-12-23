use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Request, Response, Role, StopReason, ToolOutput,
};
use serde_json::Value;

use super::support::{Flaky, Log, Retries, agent, flaky, reply};
use crate::*;

#[tokio::test]
async fn a_context_overflow_is_sent_once_and_never_resent() {
    let (agent, seen) = flaky(vec![Err(ModelError::ContextOverflow(
        "prompt is too long: 1200000 tokens > 1000000 maximum".into(),
    ))]);
    let mut observer = Retries::default();
    let outcome = agent.run("task", &mut observer).await.unwrap();
    assert_eq!(outcome.stop, StopReason::ContextExceeded);
    assert!(outcome.final_text.contains("prompt is too long"));
    assert!(outcome.final_text.contains("/handoff"));
    assert!(outcome.final_text.contains("--handoff"));
    assert!(!outcome.final_text.contains('\n'));
    assert!(observer.retries.is_empty());
    assert_eq!(outcome.messages.len(), 1);

    let again = agent
        .run_from(
            Some("try once more"),
            outcome.messages.clone(),
            Some(StopReason::ContextExceeded),
            &mut observer,
            None,
        )
        .await
        .unwrap();
    assert_eq!(again.stop, StopReason::ContextExceeded);
    assert_eq!(again.messages, outcome.messages);
    assert!(again.final_text.contains("nothing was sent"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn local_compaction_runs_without_hooks_when_the_retained_prompt_fits() {
    struct LocalClient {
        script: Arc<Flaky>,
        retained: u64,
    }

    #[async_trait]
    impl ModelClient for LocalClient {
        fn requires_local_compaction(&self) -> bool {
            true
        }

        fn client_for_local_compaction(&self) -> Option<noa_code_core::LocalCompaction> {
            Some(noa_code_core::LocalCompaction {
                trigger: Some(1_800),
                client: Box::new(Self {
                    script: self.script.clone(),
                    retained: self.retained,
                }),
            })
        }

        async fn count_input_tokens(
            &self,
            request: &Request<'_>,
        ) -> Result<Option<u64>, ModelError> {
            Ok(Some(if request.messages.len() == 1 {
                self.retained
            } else {
                2_500
            }))
        }

        async fn send(
            &self,
            request: &Request<'_>,
            on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            self.script.send(request, on_text).await
        }
    }

    for (retained, compacts) in [(800, true), (1_800, false)] {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut agent = agent(Vec::new());
        let answer = |text: &str| reply(vec![Block::Text(text.into())], StopReason::EndTurn);
        let mut results = Vec::new();
        if compacts {
            results.push(answer("Previous discussion summary"));
        }
        results.push(answer("Completed"));
        agent.client = Box::new(LocalClient {
            retained,
            script: Arc::new(Flaky {
                results: Mutex::new(results),
                seen: seen.clone(),
            }),
        });
        let old = vec![
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Earlier question".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Earlier answer".into())],
            },
        ];
        let result = agent
            .run_from(
                Some("Continue"),
                old.clone(),
                Some(StopReason::EndTurn),
                &mut Log::default(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(result.final_text, "Completed");
        assert!(result.messages.starts_with(&old));
        let requests = seen.lock().unwrap();
        if compacts {
            assert_eq!(requests.len(), 2);
            assert!(response_text(&requests[0][0].blocks).contains("Earlier question"));
            assert!(response_text(&requests[1][0].blocks).contains("Previous discussion summary"));
        } else {
            assert_eq!(requests.len(), 1);
            assert_eq!(&requests[0][..2], &old);
        }
    }
}

#[tokio::test]
async fn overflow_only_compaction_waits_for_a_recognized_error_with_or_without_hooks() {
    struct OverflowClient(Arc<Flaky>);

    #[async_trait]
    impl ModelClient for OverflowClient {
        fn client_for_local_compaction(&self) -> Option<noa_code_core::LocalCompaction> {
            Some(noa_code_core::LocalCompaction {
                trigger: None,
                client: Box::new(OverflowClient(self.0.clone())),
            })
        }

        async fn count_input_tokens(&self, _: &Request<'_>) -> Result<Option<u64>, ModelError> {
            panic!("overflow-only compaction must not count tokens before sending")
        }

        async fn send(
            &self,
            request: &Request<'_>,
            on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            self.0.send(request, on_text).await
        }
    }

    struct CompactObserver(bool);

    impl Observer for CompactObserver {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
        fn handles_auto_compaction(&self) -> bool {
            self.0
        }
    }

    for hooks in [false, true] {
        for recognized in [false, true] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let error = if recognized {
                ModelError::ContextOverflow("prompt is too long".into())
            } else {
                ModelError::Http {
                    status: 400,
                    body: "gateway rejected the request".into(),
                    retry_after: None,
                }
            };
            let answer = |text: &str| reply(vec![Block::Text(text.into())], StopReason::EndTurn);
            let mut agent = agent(Vec::new());
            agent.client = Box::new(OverflowClient(Arc::new(Flaky {
                results: Mutex::new(vec![
                    Err(error),
                    answer("Old conversation summary"),
                    answer("New answer"),
                ]),
                seen: seen.clone(),
            })));
            let old = vec![
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Old question".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text("Old answer".into())],
                },
            ];
            let result = agent
                .run_from(
                    Some("New question"),
                    old.clone(),
                    Some(StopReason::EndTurn),
                    &mut CompactObserver(hooks),
                    None,
                )
                .await
                .unwrap();
            let seen = seen.lock().unwrap();
            assert_eq!(&seen[0][..2], &old);
            assert_eq!(response_text(&seen[0][2].blocks), "New question");
            assert!(result.messages.starts_with(&old));
            if recognized {
                assert_eq!(result.stop, StopReason::EndTurn);
                assert_eq!(result.final_text, "New answer");
                assert_eq!(seen.len(), 3);
                assert!(response_text(&seen[1][0].blocks).contains("Old question"));
                assert!(response_text(&seen[2][0].blocks).contains("Old conversation summary"));
                assert_eq!(response_text(&seen[2][1].blocks), "New question");
            } else {
                assert!(matches!(result.stop, StopReason::Failed(_)));
                assert_eq!(seen.len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn a_reply_cut_by_the_context_window_is_kept_and_reported() {
    let (agent, _) = flaky(vec![reply(
        vec![Block::Text("partial work".into())],
        StopReason::ContextExceeded,
    )]);
    let outcome = agent.run("task", &mut Retries::default()).await.unwrap();
    assert_eq!(outcome.stop, StopReason::ContextExceeded);
    assert_eq!(outcome.messages.len(), 2);
    assert!(
        outcome
            .final_text
            .starts_with("partial work\n\nThe conversation no longer fits")
    );
}
