use std::sync::Arc;

use futures_util::stream::{self, StreamExt};
use noa_code_agent::Interrupt;
use serde_json::json;

use super::MESSAGE_DISPLAY;
use super::callback::{Answer, Callback};
use super::concurrent::until_interrupted;
use super::output::configured_hook_output;
use super::tool_hooks::ToolHooks;
use crate::configured_hooks::ConfiguredHook;
use crate::mcp::sdk::MAX_IN_FLIGHT_REQUESTS;

impl ToolHooks {
    pub(crate) fn has_message_display(&self) -> bool {
        self.directories.has_turn_hooks(MESSAGE_DISPLAY)
            || !self.directories.hooks_disabled() && !self.hooks.message_display.is_empty()
    }

    pub(crate) async fn message_display(
        &self,
        turn_id: &str,
        message_id: &str,
        (index, final_batch, delta): (usize, bool, &str),
        interrupt: Option<&Interrupt>,
    ) -> Option<String> {
        let shell = self.directories.shell_directory();
        let cwd = shell.as_deref().unwrap_or(&self.session.cwd);
        let mut input = json!({
            "hook_event_name": MESSAGE_DISPLAY,
            "session_id": self.session.session_id,
            "transcript_path": self.session.transcript_path.to_string_lossy(),
            "cwd": cwd,
            "turn_id": turn_id,
            "message_id": message_id,
            "index": index,
            "final": final_batch,
            "delta": delta,
        });
        if let Some(prompt) = self.directories.hook_prompt_id() {
            input["prompt_id"] = json!(prompt);
        }
        let encoded: Arc<str> = format!("{input}\n").into();
        let commands = stream::iter(
            self.directories
                .turn_hooks(MESSAGE_DISPLAY, "")
                .filter(ConfiguredHook::enabled),
        )
        .map(|hook| {
            let encoded = encoded.clone();
            async move {
                Ok(
                    configured_hook_output(cwd, false, &hook, encoded, MESSAGE_DISPLAY)
                        .await
                        .and_then(Result::ok),
                )
            }
        })
        .buffer_unordered(MAX_IN_FLIGHT_REQUESTS);
        let tool_use_id = format!("{message_id}-{index}");
        let host = self
            .session
            .host
            .as_ref()
            .filter(|_| !self.directories.hooks_disabled());
        let callbacks = if host.is_some() {
            &*self.hooks.message_display
        } else {
            &[]
        };
        let input = &input;
        let tool_use_id = tool_use_id.as_str();
        let callbacks = stream::iter(callbacks.iter().cloned())
            .map(move |callback: Callback| async move {
                let host = host.expect("SDK display hook host").clone();
                match callback.call(host.clone(), input, Some(tool_use_id)).await {
                    Answer::Output(output) => Ok(Some(output)),
                    Answer::Failed => {
                        self.emit_notice(callback.failure(MESSAGE_DISPLAY).0);
                        Ok(None)
                    }
                    Answer::TimedOut => Err(()),
                }
            })
            .buffer_unordered(MAX_IN_FLIGHT_REQUESTS);
        let collect =
            stream::select(commands, callbacks).fold(Ok::<_, ()>(None), |last, answer| {
                std::future::ready(last.and_then(|last| {
                    let display =
                        answer?
                            .filter(|answer| answer["async"] != true)
                            .and_then(|answer| {
                                answer["hookSpecificOutput"]["displayContent"]
                                    .as_str()
                                    .map(str::to_owned)
                            });
                    Ok(display.or(last))
                }))
            });
        let result = until_interrupted(interrupt, collect).await;
        if let Some(host) = host
            && !self.hooks.message_display.is_empty()
        {
            let _ = host.flush().await;
        }
        result?.ok().flatten()
    }
}
