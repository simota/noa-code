use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::Poll;

use futures_util::stream::StreamExt;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::callback::{Answer, Callback};
use crate::managed_sessions::random_session_id;
use crate::mcp::sdk::{Host, MAX_IN_FLIGHT_REQUESTS};
use crate::model_switch_hooks::PRE_MODEL_SWITCH;

#[derive(Clone)]
pub(crate) struct ModelSwitchCallbacks {
    pub(super) host: Host,
    pub(super) before: Arc<[Callback]>,
    pub(super) after: Arc<[Callback]>,
}

impl ModelSwitchCallbacks {
    pub(crate) fn has_after(&self, canonical: Option<&str>) -> bool {
        self.after
            .iter()
            .any(|callback| canonical.is_none_or(|model| callback.matches(model)))
    }

    pub(crate) async fn run(
        &self,
        canonical: Option<&str>,
        event: &'static str,
        input: &Value,
        dispatched: Option<oneshot::Sender<()>>,
    ) -> Vec<Result<Value, String>> {
        let callbacks = if event == PRE_MODEL_SWITCH {
            &self.before
        } else {
            &self.after
        };
        let matched: Vec<_> = callbacks
            .iter()
            .filter(|callback| canonical.is_none_or(|model| callback.matches(model)))
            .cloned()
            .collect();
        if matched.is_empty() {
            return Vec::new();
        }
        let failure = || Err(format!("a {event} hook failed before answering"));
        let Ok(id) = random_session_id() else {
            return vec![failure()];
        };
        let mut input = input.clone();
        input
            .as_object_mut()
            .expect("model switch hook input")
            .remove("permission_mode");
        if input["transcript_path"] == ""
            && let Some(session) = input["session_id"].as_str().filter(|id| !id.is_empty())
        {
            input["transcript_path"] = json!(crate::sdk_transcript_path(session, None));
        }
        let work = futures_util::stream::iter(matched.into_iter().enumerate())
            .map(|(index, callback)| {
                let input = &input;
                let id = id.as_str();
                async move {
                    let answer = callback.call(self.host.clone(), input, Some(id)).await;
                    (index, callback, answer)
                }
            })
            .buffer_unordered(MAX_IN_FLIGHT_REQUESTS)
            .collect::<Vec<_>>();
        tokio::pin!(work);
        let mut answers = if let Some(dispatched) = dispatched {
            let started = poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx))).await;
            self.host.flush().await;
            let _ = dispatched.send(());
            match started {
                Poll::Ready(answers) => answers,
                Poll::Pending => work.await,
            }
        } else {
            work.await
        };
        if event == PRE_MODEL_SWITCH
            && answers
                .iter()
                .any(|(_, _, answer)| matches!(answer, Answer::TimedOut))
        {
            self.host.flush().await;
        }
        answers.sort_unstable_by_key(|(index, _, _)| *index);
        answers
            .into_iter()
            .filter_map(|(_, callback, answer)| match answer {
                Answer::Output(output) if output["async"] != true => Some(Ok(output)),
                Answer::TimedOut => Some(failure()),
                Answer::Failed if callback.block_on_failure => {
                    let (_, detail) = callback.failure(event);
                    Some(Err(format!(
                        "[callback]: failed; blocking because onFailure is \"block\"\u{fffd}{detail}"
                    )))
                }
                _ => None,
            })
            .collect()
    }
}
