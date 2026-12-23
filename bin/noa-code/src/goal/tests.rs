use super::*;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_code_agent::Agent;
use noa_code_agent::{
    GoalVerdict, HookFeedback, Interrupt, SessionJournal, StopCheck, StopFailure,
};
use noa_code_core::{Block, Message, ModelClient, ModelError, Request, Role, StopReason};
use noa_code_core::{Response, ToolContext};
use serde_json::{Value, json};
use std::collections::VecDeque;
use tokio::sync::Notify;

mod continuation;
mod idle;

struct Script {
    replies: Mutex<VecDeque<&'static str>>,
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
}

#[noa_code_core::async_trait]
impl ModelClient for Script {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'a> FnMut(&'a str) + Send),
    ) -> Result<Response, ModelError> {
        assert!(request.tools.is_empty());
        self.requests
            .lock()
            .unwrap()
            .push(request.messages.to_vec());
        let text = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("expected model call");
        Ok(Response {
            blocks: vec![Block::Text(text.into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: Some(1),
        })
    }
}

impl Script {
    fn new(replies: impl IntoIterator<Item = &'static str>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Arc::default(),
        }
    }
}

const CONDITION: &str = "Report the number of tests passing.";

const CONTINUE: &str = r#"{"verdict":"continue","reason":"Provide the count."}"#;

const ACHIEVED: &str = r#"{"verdict":"achieved","reason":"The count is six."}"#;

fn evaluator(
    journal: &SessionJournal,
    replies: impl IntoIterator<Item = &'static str>,
) -> Evaluator {
    Evaluator {
        client: Box::new(Script::new(replies)),
        model: "fixture-evaluator".into(),
        usage: journal.usage_recorder(),
        spend: crate::usage_view::Spend::with_limit(None),
    }
}
