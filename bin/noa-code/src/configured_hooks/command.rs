use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use noa_code_tools::hooks::{AsyncCommandOutput, CommandHook, HookEnvironmentFile};
use serde_json::{Map, Value, json};

use super::lifecycle::HookLifecycle;
use super::runtime::{HookRuntime, HookTimings};
use crate::background_tasks::{AsyncHookContext, AsyncHookResult, HookText, Tasks};
use crate::mcp::elicitation;
use crate::sdk_hooks::{SESSION_START, SETUP};

#[cfg(test)]
mod tests;

pub(super) struct HookProcessRuntime {
    pub(super) tasks: Tasks,
    pub(super) stream_events: bool,
    pub(super) include_hook_events: bool,
    pub(super) wait_for_startup: bool,
}

#[derive(Clone)]
pub(crate) struct HookCommand(Arc<HookCommandState>);

struct HookCommandState {
    runtime: Arc<OnceLock<HookProcessRuntime>>,
    event: Arc<str>,
    timings: HookTimings,
}

impl PartialEq for HookCommand {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.runtime, &other.0.runtime) && self.0.event == other.0.event
    }
}

impl HookCommand {
    pub(super) fn new(runtime: &HookRuntime, event: &str) -> Self {
        Self(Arc::new(HookCommandState {
            runtime: runtime.command_runtime.clone(),
            event: Arc::from(event),
            timings: runtime.timings.clone(),
        }))
    }

    fn lifecycle_enabled(&self) -> bool {
        self.0.runtime.get().is_some_and(|runtime| {
            runtime.stream_events
                && (runtime.include_hook_events
                    || matches!(self.0.event.as_ref(), SESSION_START | SETUP))
        })
    }

    pub(super) fn startup_in_background(&self, hook: &CommandHook) -> bool {
        hook.runs_in_background()
            && !self
                .0
                .runtime
                .get()
                .is_some_and(|runtime| runtime.wait_for_startup)
    }

    fn lifecycle(&self, input: &Value, background: bool) -> Option<HookLifecycle> {
        let id = input["session_id"].as_str().filter(|id| !id.is_empty())?;
        HookLifecycle::new(id, &self.0.event, input, background)
    }

    pub(super) async fn observe<T>(
        &self,
        input: &[u8],
        work: impl Future<Output = io::Result<T>>,
    ) -> io::Result<T> {
        let started = Instant::now();
        let result = if self.lifecycle_enabled()
            && let Ok(input) = serde_json::from_slice(input)
            && let Some(lifecycle) = self.lifecycle(&input, false)
        {
            let work = Box::pin(work);
            lifecycle
                .run(async { Some(work.await) })
                .await
                .expect("foreground hook result")
        } else {
            work.await
        };
        self.0.timings.record(&self.0.event, started.elapsed());
        result
    }

    pub(super) fn spawn(
        &self,
        hook: &CommandHook,
        cwd: &Path,
        input: &[u8],
        timeout: Duration,
        environment: Option<HookEnvironmentFile>,
    ) -> Value {
        let hook = hook.clone();
        let cwd = cwd.to_owned();
        let session = serde_json::from_slice::<Value>(input).unwrap_or(Value::Null);
        let prompt_id = session["prompt_id"].as_str().map(str::to_owned);
        let id = session["session_id"].as_str().filter(|id| !id.is_empty());
        let runtime = self.0.runtime.get();
        let lifecycle = self
            .lifecycle_enabled()
            .then(|| self.lifecycle(&session, true))
            .flatten();
        let input = input.to_vec();
        let event = self.0.event.clone();
        let timings = self.0.timings.clone();
        let discard_output = matches!(
            event.as_ref(),
            SETUP | elicitation::EVENT | elicitation::RESULT
        );
        let rewake = hook.async_rewake() && !discard_output;
        let work = async move {
            let started = Instant::now();
            let output = hook.run_async(&cwd, &input, timeout, environment).await;
            timings.record(&event, started.elapsed());
            let output = output?;
            if discard_output {
                return Ok(None);
            }
            let result = match output {
                Some(AsyncCommandOutput::Rewake(output)) => Some(AsyncHookResult::Rewake(output)),
                Some(AsyncCommandOutput::Context(output)) => {
                    async_hook_text(&event, &output).map(|text| {
                        AsyncHookResult::Context(AsyncHookContext {
                            start_command: (event.as_ref() == "SessionStart")
                                .then(|| hook.command_fingerprint()),
                            event,
                            prompt_id,
                            text,
                        })
                    })
                }
                None => None,
            };
            Ok(result)
        };
        if self.0.event.as_ref() != "SessionEnd"
            && let Some((runtime, id)) = runtime.zip(id)
        {
            runtime
                .tasks
                .run_async_hook(id, self.0.event.clone(), rewake, lifecycle, work);
        } else if let Some(lifecycle) = lifecycle {
            tokio::spawn(lifecycle.run(async { Some(work.await) }));
        } else {
            tokio::spawn(work);
        }
        json!({"async":true})
    }
}

fn async_hook_text(event: &str, output: &[u8]) -> Option<HookText> {
    let output = std::str::from_utf8(output).ok()?;
    let text = |value: &Value| {
        value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .map(|text| text.chars().take(10_000).collect::<String>())
    };
    let parse = |line: &str| {
        let fields = serde_json::from_str::<Map<String, Value>>(line).ok()?;
        let additional = fields
            .get("hookSpecificOutput")
            .filter(|specific| crate::sdk_hooks::valid_specific_event(event, specific))
            .and_then(|specific| specific.get("additionalContext"))
            .and_then(text);
        let system = fields.get("systemMessage").and_then(text);
        (additional.is_some() || system.is_some()).then_some(HookText { additional, system })
    };
    parse(output).or_else(|| output.lines().rev().find_map(parse))
}
