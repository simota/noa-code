use std::sync::Arc;

use futures_util::stream::{FuturesUnordered, StreamExt};
use noa_code_tools::AskUserQuestion;
use serde_json::{Value, json};

use super::output::{event, nonempty_string};
use super::tool_dispatch::{ToolHookAnswer, ToolHookSource};
use super::tool_hooks::ToolHooks;
use super::{PERMISSION_REQUEST, ToolEvent};
use crate::mcp::sdk::MAX_IN_FLIGHT_REQUESTS;

impl ToolHooks {
    pub(super) async fn permission_hook_decision(
        &self,
        tool: &str,
        name: &str,
        args: &Value,
        canonical_args: &Value,
    ) -> Option<Value> {
        let mut input = self.base_input(PERMISSION_REQUEST);
        input["tool_name"] = json!(name);
        input["tool_input"] = canonical_args.clone();
        input["permission_suggestions"] = json!([]);
        if let Some(provenance) = self.session.mcp.tool_provenance(tool) {
            input["mcp_server"] = provenance;
        }
        let commands: FuturesUnordered<_> = self
            .command_tool_hooks(ToolEvent::Permission, tool, args, &input)
            .into_iter()
            .collect();
        let monitor_command = name == "Monitor" && args["command"].is_string();
        let callbacks: Vec<_> = self.session.host.as_ref().map_or_else(Vec::new, |host| {
            self.hooks
                .permission_request
                .iter()
                .filter(|callback| {
                    callback.matches_tool(tool, name)
                        || monitor_command && callback.bash_only_for_monitor(name)
                })
                .map(|callback| (host.clone(), callback.clone()))
                .collect()
        });
        let payload = Arc::new(input);
        let callbacks = futures_util::stream::iter(callbacks)
            .map(|(host, callback)| {
                let payload = payload.clone();
                let name = name.to_owned();
                async move {
                    let answer = callback.call(host, &payload, None).await;
                    callback.tool_answer(ToolEvent::Permission, &name, answer)
                }
            })
            .buffer_unordered(MAX_IN_FLIGHT_REQUESTS);
        let mut pending = std::pin::pin!(futures_util::stream::select(commands, callbacks));
        while let Some(answer) = pending.next().await {
            match answer {
                Some(ToolHookAnswer::Output(mut output, ToolHookSource { bash_only, .. }))
                    if output["async"] != true =>
                {
                    if let Some(message) = nonempty_string(&output["systemMessage"]) {
                        self.emit_notice(event(
                            "notice",
                            format!("{PERMISSION_REQUEST} says: {message}"),
                        ));
                    }
                    if output["continue"] == false {
                        return Some(json!({"behavior":"deny","interrupt":true,
                            "message":output["stopReason"].as_str().unwrap_or("PermissionRequest stopped the turn")}));
                    }
                    let decision = output["hookSpecificOutput"]["decision"].take();
                    if decision["behavior"] == "deny"
                        || decision["behavior"] == "allow"
                            && !bash_only
                            && (name != AskUserQuestion::NAME
                                || AskUserQuestion::accepted_answer(
                                    canonical_args,
                                    decision["updatedInput"].clone(),
                                )
                                .is_ok())
                    {
                        return Some(decision);
                    }
                }
                Some(ToolHookAnswer::Warning { notice, block }) => {
                    self.emit_notice(notice);
                    if let Some(detail) = block {
                        return Some(json!({"behavior":"deny","message":detail}));
                    }
                }
                _ => (),
            }
        }
        None
    }
}
