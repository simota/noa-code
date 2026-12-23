use futures_util::future::BoxFuture;
use futures_util::stream::StreamExt;
use serde_json::Value;

use super::callback::{Answer, invoke_callbacks};
use super::registration::Hooks;
use super::{CONFIG_CHANGE, INSTRUCTIONS_LOADED, NOTIFICATION};
use crate::managed_sessions::random_session_id;
use crate::mcp::sdk::{Host, MAX_IN_FLIGHT_REQUESTS};

impl Hooks {
    pub(crate) fn observer_callbacks(
        &self,
        host: &Host,
        input: Value,
    ) -> Option<BoxFuture<'static, ()>> {
        let (callbacks, matcher_field) = match input["hook_event_name"].as_str() {
            Some(INSTRUCTIONS_LOADED) => (&self.instructions_loaded, "load_reason"),
            Some(NOTIFICATION) => (&self.notification, "notification_type"),
            _ => return None,
        };
        if callbacks.is_empty() {
            return None;
        }
        let callbacks = callbacks.clone();
        let host = host.clone();
        Some(Box::pin(async move {
            let input = &input;
            let value = input[matcher_field]
                .as_str()
                .expect("hook observer matcher input");
            let matching = callbacks.iter().filter(|callback| callback.matches(value));
            futures_util::stream::iter(matching)
                .for_each_concurrent(MAX_IN_FLIGHT_REQUESTS, |callback| {
                    let host = host.clone();
                    async move {
                        let _ = callback.call(host, input, None).await;
                    }
                })
                .await;
        }))
    }

    pub(crate) async fn config_change(&self, host: &Host, source: &str, input: &Value) -> bool {
        let callbacks = self
            .config_change
            .iter()
            .filter(|hook| hook.matches(source));
        let Ok(id) = random_session_id() else {
            return false;
        };
        let Ok(Some(answers)) = invoke_callbacks(callbacks, host, input, Some(&id), None).await
        else {
            return false;
        };
        let mut blocked = false;
        for (callback, answer) in answers {
            match answer {
                Answer::Output(output) => {
                    blocked |= output["async"] != true && output["decision"] == "block";
                }
                Answer::Failed => {
                    let (mut event, _) = callback.failure(CONFIG_CHANGE);
                    let session = input["session_id"].as_str().expect("config hook session");
                    if crate::print_output::identify_event(session, &mut event).is_ok() {
                        host.event(event);
                    }
                    blocked |= callback.block_on_failure;
                }
                Answer::TimedOut => blocked |= callback.block_on_failure,
            }
        }
        blocked
    }
}
