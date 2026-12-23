use std::io;
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::Interrupt;
use noa_code_tools::hooks;
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::ToolEvent;
use super::concurrent::until_interrupted;
use super::output::{event, valid_output};
use super::tool_dispatch::{ToolHookAnswer, ToolHookSource};
use crate::mcp::sdk::{Host, MAX_IN_FLIGHT_REQUESTS};

#[derive(Clone)]
pub(super) struct Callback {
    pub(super) id: String,
    pub(super) timeout: Duration,
    pub(super) block_on_failure: bool,
    pub(super) matcher: Option<Arc<str>>,
}

pub(super) enum Answer {
    Output(Value),
    Failed,
    TimedOut,
}

pub(super) async fn invoke_callbacks<'a>(
    callbacks: impl Iterator<Item = &'a Callback>,
    host: &Host,
    input: &Value,
    tool_use_id: Option<&str>,
    interrupt: Option<&Interrupt>,
) -> io::Result<Option<Vec<(&'a Callback, Answer)>>> {
    let input = Arc::new(input.clone());
    let mut pending = JoinSet::new();
    let mut matched = Vec::new();
    let work = async {
        let mut callbacks = callbacks;
        let mut answers = Vec::new();
        loop {
            while pending.len() < MAX_IN_FLIGHT_REQUESTS
                && let Some(callback) = callbacks.next()
            {
                let index = matched.len();
                matched.push(callback);
                let callback = callback.clone();
                let (host, input, tool_use_id) =
                    (host.clone(), input.clone(), tool_use_id.map(str::to_owned));
                pending.spawn(async move {
                    (
                        index,
                        callback.call(host, &input, tool_use_id.as_deref()).await,
                    )
                });
            }
            let Some(result) = pending.join_next().await else {
                break;
            };
            answers.push(result.map_err(io::Error::other)?);
        }
        Ok::<_, io::Error>(answers)
    };
    let answers = until_interrupted(interrupt, work).await;
    let Some(answers) = answers else {
        pending.shutdown().await;
        return Ok(None);
    };
    let mut answers = answers?;
    answers.sort_unstable_by_key(|(index, _)| *index);
    Ok(Some(
        answers
            .into_iter()
            .map(|(index, answer)| (matched[index], answer))
            .collect(),
    ))
}

impl Callback {
    pub(super) fn matches(&self, value: &str) -> bool {
        self.matcher
            .as_deref()
            .is_none_or(|matcher| hooks::matches_event(matcher, value))
    }

    pub(super) fn matches_tool(&self, name: &str, canonical: &str) -> bool {
        self.matcher
            .as_deref()
            .is_none_or(|matcher| matches_tool(matcher, name, canonical))
    }

    pub(super) fn bash_only_for_monitor(&self, name: &str) -> bool {
        name == "Monitor"
            && !self.matches_tool("Monitor", "Monitor")
            && self.matches_tool("bash", "Bash")
    }

    pub(super) fn failure(&self, event_name: &str) -> (Value, String) {
        let detail = format!(
            "Hook callback {} failed: the SDK host replied with an error or an invalid answer.",
            self.id
        );
        let suffix = if self.block_on_failure {
            " onFailure is \"block\", so this failure counts as a block."
        } else {
            ""
        };
        let mut notice = event("warning", format!("{event_name}: {detail}{suffix}"));
        notice["tag"] = json!("hook_callback_failed");
        (notice, detail)
    }

    pub(super) fn tool_answer(
        &self,
        event_type: ToolEvent,
        name: &str,
        answer: Answer,
    ) -> Option<ToolHookAnswer> {
        let event_name = event_type.name();
        match answer {
            Answer::Output(output) => Some(ToolHookAnswer::Output(
                output,
                ToolHookSource {
                    bash_only: self.bash_only_for_monitor(name),
                    live_sdk: true,
                    label: None,
                },
            )),
            Answer::Failed => {
                let (notice, detail) = self.failure(event_name);
                let block = if self.block_on_failure && event_type == ToolEvent::Before {
                    Some(format!(
                        "[callback]: failed; blocking because onFailure is \"block\". {detail}"
                    ))
                } else {
                    self.block_on_failure.then_some(detail)
                };
                Some(ToolHookAnswer::Warning { notice, block })
            }
            Answer::TimedOut
                if event_type == ToolEvent::Before
                    || event_type == ToolEvent::Permission && self.block_on_failure =>
            {
                let detail = format!(
                    "{event_name} hook callback timed out after {}ms",
                    self.timeout.as_millis()
                );
                Some(ToolHookAnswer::Warning {
                    notice: event("warning", detail.clone()),
                    block: Some(detail),
                })
            }
            Answer::TimedOut => None,
        }
    }

    pub(super) async fn call(
        &self,
        host: Host,
        input: &Value,
        tool_use_id: Option<&str>,
    ) -> Answer {
        let mut request = json!({
            "subtype": "hook_callback",
            "callback_id": self.id,
            "input": input,
        });
        if let Some(id) = tool_use_id {
            request["tool_use_id"] = json!(id);
        }
        match tokio::time::timeout(self.timeout, host.request(request)).await {
            Ok(Ok(output))
                if valid_output(
                    input["hook_event_name"].as_str().expect("hook event"),
                    &output,
                ) =>
            {
                Answer::Output(output)
            }
            Ok(_) => Answer::Failed,
            Err(_) => Answer::TimedOut,
        }
    }
}

pub(super) fn matches_tool(matcher: &str, name: &str, canonical: &str) -> bool {
    hooks::matches_event(matcher, canonical)
        || name != canonical && hooks::matches_event(matcher, name)
}
