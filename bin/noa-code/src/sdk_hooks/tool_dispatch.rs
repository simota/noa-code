use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Instant;

use noa_code_agent::{Interrupt, ToolInvocation};
use serde_json::{Value, json};

use super::ToolEvent;
use super::callback::matches_tool;
use super::concurrent::until_interrupted;
use super::output::{configured_hook_output, event};
use super::tool_hooks::ToolHooks;
use super::tool_input::sdk_tool_input;
use crate::print_output::canonical_tool;

pub(super) enum ToolHookAnswer {
    Output(Value, ToolHookSource),
    Warning {
        notice: Value,
        block: Option<String>,
    },
}

#[derive(Default)]
pub(super) struct ToolHookSource {
    pub(super) bash_only: bool,
    pub(super) live_sdk: bool,
    pub(super) label: Option<Arc<str>>,
}

impl ToolHooks {
    pub(super) async fn invoke_tool_hooks(
        &self,
        tool_event: ToolEvent,
        call: &ToolInvocation<'_>,
        input: &Value,
        interrupt: Option<&Interrupt>,
    ) -> io::Result<Option<Vec<ToolHookAnswer>>> {
        let hook_started = Instant::now();
        let is_pre = matches!(tool_event, ToolEvent::Before | ToolEvent::Denied);
        let name = canonical_tool(&call.spec.name);
        let monitor_command = is_pre && name == "Monitor" && call.input["command"].is_string();
        let callbacks = match tool_event {
            ToolEvent::Before => &self.hooks.pre_tool,
            ToolEvent::Success => &self.hooks.post_tool,
            ToolEvent::Failure => &self.hooks.tool_failure,
            ToolEvent::Permission => &self.hooks.permission_request,
            ToolEvent::Denied => &self.hooks.permission_denied,
            ToolEvent::SkillShell => {
                unreachable!("skill shell commands go through SkillShellGuard")
            }
        };
        let matching_callbacks: Vec<_> = callbacks
            .iter()
            .filter(|callback| {
                callback.matches_tool(&call.spec.name, name)
                    || monitor_command && callback.bash_only_for_monitor(name)
            })
            .collect();
        let command_futures =
            self.command_tool_hooks(tool_event, &call.spec.name, call.input, input);
        let num_hooks = matching_callbacks.len() + command_futures.len();
        let sdk = self.invoke_sdk_callbacks(
            matching_callbacks.into_iter(),
            input,
            Some(call.id),
            interrupt,
        );
        let commands = async {
            futures_util::future::join_all(command_futures)
                .await
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
        };
        let (commands, callbacks) = tokio::join!(until_interrupted(interrupt, commands), sdk);
        let (Some(mut answers), Some(callbacks)) = (commands, callbacks?) else {
            self.record_cancelled_tool_hooks(tool_event, name, num_hooks, hook_started);
            return Ok(None);
        };
        answers.extend(
            callbacks
                .into_iter()
                .filter_map(|(callback, answer)| callback.tool_answer(tool_event, name, answer)),
        );
        self.record_tool_hook_results(tool_event, name, num_hooks, hook_started, &answers);
        Ok(Some(answers))
    }

    pub(super) fn command_tool_hooks<'a>(
        &'a self,
        tool_event: ToolEvent,
        tool: &'a str,
        args: &Value,
        input: &Value,
    ) -> Vec<impl Future<Output = Option<ToolHookAnswer>> + Send + 'a + use<'a>> {
        let event_name = tool_event.name();
        let name = canonical_tool(tool);
        let monitor_command = matches!(
            tool_event,
            ToolEvent::Before | ToolEvent::Permission | ToolEvent::Denied
        ) && name == "Monitor"
            && args["command"].is_string();
        let encoded: Arc<str> = format!("{input}\n").into();
        let cwd = &self.session.cwd;
        self.directories
            .tool_hooks(tool_event)
            .filter_map(|entry| {
                let matches = matches_tool(&entry.matcher, tool, name);
                if matches
                    && entry
                        .hook
                        .matches_tool_condition(name, args, cwd, &entry.directory)
                {
                    Some((entry.hook, entry.label, false, false))
                } else if monitor_command
                    && (matches || matches_tool(&entry.matcher, "bash", "Bash"))
                    && entry
                        .hook
                        .matches_tool_condition("Bash", args, cwd, &entry.directory)
                {
                    Some((entry.hook, entry.label, true, !matches))
                } else {
                    None
                }
            })
            .map(|(hook, label, bash_only, bash_input)| {
                let input = if bash_input {
                    let mut input = input.clone();
                    input["tool_name"] = json!("Bash");
                    input["tool_input"] = sdk_tool_input("Bash", args, cwd);
                    format!("{input}\n").into()
                } else {
                    encoded.clone()
                };
                async move {
                    let error = match configured_hook_output(
                        cwd,
                        !self.session.print && self.session.host.is_none(),
                        &hook,
                        input,
                        event_name,
                    )
                    .await?
                    {
                        Ok(answer) => {
                            return Some(ToolHookAnswer::Output(
                                answer,
                                ToolHookSource {
                                    bash_only,
                                    label: Some(label),
                                    ..ToolHookSource::default()
                                },
                            ));
                        }
                        Err(error) => error,
                    };
                    let detail = format!(
                        "{event_name} {} hook for {name} failed: {error}",
                        hook.kind()
                    );
                    Some(ToolHookAnswer::Warning {
                        notice: event("warning", detail.clone()),
                        block: hook
                            .blocks_tool_on_error(event_name, &error)
                            .then_some(detail),
                    })
                }
            })
            .collect()
    }

    fn record_cancelled_tool_hooks(
        &self,
        tool_event: ToolEvent,
        name: &str,
        num_hooks: usize,
        hook_started: Instant,
    ) {
        if num_hooks == 0 || !self.telemetry.detailed_beta_tracing() {
            return;
        }
        let event_name = tool_event.name();
        self.telemetry
            .record_hook_span(crate::telemetry::HookSpanRecord {
                hook_event: event_name,
                hook_name: &format!("{event_name}:{name}"),
                num_hooks,
                hook_definitions: None,
                duration: hook_started.elapsed(),
                num_success: 0,
                num_blocking: 0,
                num_non_blocking_error: 0,
                num_cancelled: num_hooks,
                failed: false,
            });
    }

    fn record_tool_hook_results(
        &self,
        tool_event: ToolEvent,
        name: &str,
        num_hooks: usize,
        hook_started: Instant,
        answers: &[ToolHookAnswer],
    ) {
        if num_hooks == 0 || !self.telemetry.detailed_beta_tracing() {
            return;
        }
        let mut num_blocking = 0usize;
        let mut num_error = 0usize;
        for answer in answers {
            match answer {
                ToolHookAnswer::Output(out, _) => {
                    let decision = out["hookSpecificOutput"]["permissionDecision"]
                        .as_str()
                        .or_else(|| out["decision"].as_str());
                    if matches!(decision, Some("deny" | "block")) {
                        num_blocking += 1;
                    }
                }
                ToolHookAnswer::Warning { block, .. } => {
                    if block.is_some() {
                        num_blocking += 1;
                    } else {
                        num_error += 1;
                    }
                }
            }
        }
        let num_success = num_hooks.saturating_sub(num_blocking + num_error);
        let event_name = tool_event.name();
        let defs = json!({"event": event_name, "tool": name, "count": num_hooks}).to_string();
        self.telemetry
            .record_hook_span(crate::telemetry::HookSpanRecord {
                hook_event: event_name,
                hook_name: &format!("{event_name}:{name}"),
                num_hooks,
                hook_definitions: Some(&defs),
                duration: hook_started.elapsed(),
                num_success,
                num_blocking,
                num_non_blocking_error: num_error,
                num_cancelled: 0,
                failed: num_error > 0,
            });
    }
}
