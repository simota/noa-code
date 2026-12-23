use std::sync::Arc;

use serde_json::{Value, json};

use super::callback::{Answer, Callback, invoke_callbacks};
use crate::mcp::elicitation;
use crate::mcp::sdk::Host;

#[derive(Clone, Default)]
pub(crate) struct ElicitationCallbacks {
    pub(super) before: Arc<[Callback]>,
    pub(super) after: Arc<[Callback]>,
}

impl ElicitationCallbacks {
    pub(crate) async fn outputs(
        &self,
        event: &str,
        server: &str,
        host: &Host,
        input: &Value,
    ) -> Vec<Value> {
        let callbacks = if event == elicitation::RESULT {
            &self.after
        } else {
            &self.before
        };
        let matching = callbacks.iter().filter(|callback| callback.matches(server));
        let Ok(Some(answers)) = invoke_callbacks(matching, host, input, None, None).await else {
            return Vec::new();
        };
        answers
            .into_iter()
            .filter_map(|(callback, answer)| match answer {
                Answer::Output(output) => Some(output),
                _ if callback.block_on_failure => Some(json!({"decision":"block"})),
                _ => None,
            })
            .collect()
    }
}
