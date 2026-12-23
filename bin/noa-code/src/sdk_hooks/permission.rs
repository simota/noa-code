use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use noa_code_agent::Interrupt;
use noa_code_core::{ToolDisposition, ToolOutput};
use noa_code_tools::{ApprovalCountdown, ClaudePermissionMode};
use serde_json::{Value, json};

use super::concurrent::until_interrupted;
use super::output::event;
use super::terminal_approval::TerminalAsk;
use super::tool_hooks::ToolHooks;
use super::tool_input::{harness_tool_input, sdk_tool_input};
use crate::permission_controls;
use crate::print_output::canonical_tool;
use crate::tui::approval_choices;

#[derive(Default)]
pub(super) struct AskOptions<'a> {
    pub(super) reason: Option<String>,
    pub(super) hook_label: Option<Arc<str>>,
    pub(super) blocked_path: Option<&'a Path>,
    pub(super) review_rewrite: bool,
    pub(super) plan_review: bool,
    pub(super) countdown: Option<ApprovalCountdown>,
    pub(super) bash_auto_mode: bool,
    pub(super) terminal_only: bool,
    pub(super) mcp_skill: Option<(&'a str, Option<&'a Arc<std::sync::atomic::AtomicBool>>)>,
}

pub(super) const AUTO_PROMPT_TIMEOUT: &str = "Auto mode permission prompt timed out";
pub(super) const USER_DECLINED: &str = "Declined by the user.";
pub(super) const NO_PERMISSION_RESPONDER: &str =
    "Nobody can approve this permission request. Do not retry this tool call.";
const REMOVAL_TIMEOUT_LIMIT: u8 = 3;

#[derive(Default)]
pub(super) struct PermissionApproval {
    pub(super) replacement: Option<Value>,
    pub(super) from_hook: bool,
    pub(super) updates: Vec<Value>,
}

impl ToolHooks {
    pub(super) fn apply_permission_updates(&self, output: &ToolOutput, updates: &[Value]) {
        if matches!(output.disposition, ToolDisposition::Completed(_)) {
            self.apply_approved_permission_updates(updates);
        }
    }

    pub(super) fn apply_approved_permission_updates(&self, updates: &[Value]) {
        if !updates.is_empty()
            && let Err(error) = self
                .session
                .permissions
                .apply_sdk_updates(&self.session.cwd, &json!(updates))
        {
            self.emit_notice(event(
                "warning",
                format!("SDK permission update failed: {error}"),
            ));
        }
    }

    pub(super) async fn ask(
        &self,
        tool: &str,
        id: &str,
        args: &Value,
        options: AskOptions<'_>,
        interrupt: Option<&Interrupt>,
    ) -> Result<PermissionApproval, String> {
        let name = canonical_tool(tool);
        if self.session.rules.prompts_disabled() {
            return Err(self.no_prompt(&options));
        }
        let input = sdk_tool_input(name, args, &self.session.cwd);
        let request = self.permission_request(name, &input, id, &options);
        let bash_command = args["command"].as_str().filter(|_| options.bash_auto_mode);
        let switch_to_auto = AtomicBool::default();
        let approval = async {
            let mut removal_timeouts = if options.countdown
                == Some(ApprovalCountdown::CriticalRemoval)
            {
                let timeouts = self
                    .session
                    .permissions
                    .removal_timeouts()
                    .lock_owned()
                    .await;
                if *timeouts >= REMOVAL_TIMEOUT_LIMIT {
                    return Err(format!(
                        "{}. Three removal prompts timed out. Additional critical removals require a new user message.",
                        self.no_prompt(&options)
                    ));
                }
                Some(timeouts)
            } else {
                None
            };
            let by_hook = async {
                if options.review_rewrite || options.plan_review {
                    return None;
                }
                self.permission_hook_decision(tool, name, args, &input)
                    .await
                    .map(|reply| (reply, true))
            };
            let host = self
                .session
                .host
                .as_ref()
                .filter(|_| self.session.permission_host && !options.terminal_only);
            let mcp_prompt = self
                .session
                .mcp_permission_prompt
                .as_deref()
                .filter(|_| !options.terminal_only);
            if host.is_none() && mcp_prompt.is_none() {
                if options.plan_review {
                    return Err(self.no_prompt(&options));
                }
                if let Some(reply) = by_hook.await {
                    return Ok(reply);
                }
                if self.session.deny_unanswered_permissions {
                    return Err(self.no_prompt(&options));
                }
                let prompt = TerminalAsk {
                    tool,
                    name,
                    id,
                    args,
                    input: &input,
                    decision_reason: request["decision_reason"].as_str(),
                    bash_command,
                    switch_to_auto: &switch_to_auto,
                };
                return self
                    .ask_in_terminal(prompt, &options, &mut removal_timeouts, interrupt)
                    .await;
            }
            let by_host = async {
                if let Some(prompt) = mcp_prompt {
                    Box::pin(self.session.mcp.permission_prompt(prompt, name, id, &input)).await
                } else {
                    host.expect("permission responder")
                        .request_permission(
                            &self.session.cwd,
                            request,
                            self.agent_id.is_none() && approval_choices::supports_comments(name),
                        )
                        .await
                        .map_err(|_| "SDK host failed to answer the permission request".into())
                }
            };
            tokio::pin!(by_hook, by_host);
            tokio::select! {
                biased;
                reply = &mut by_host => match reply {
                    Ok(reply) => Ok((reply, false)),
                    Err(error) => by_hook.await.ok_or(error),
                },
                reply = &mut by_hook => match reply {
                    Some(reply) => Ok(reply),
                    None => by_host.await.map(|reply| (reply, false)),
                },
            }
        };
        let (reply, from_hook) = until_interrupted(interrupt, approval)
            .await
            .ok_or("Tool approval interrupted")??;
        self.accept_reply(
            name,
            &input,
            (reply, from_hook),
            bash_command,
            &switch_to_auto,
            interrupt,
        )
    }

    fn accept_reply(
        &self,
        name: &str,
        input: &Value,
        (mut reply, from_hook): (Value, bool),
        bash_command: Option<&str>,
        switch_to_auto: &AtomicBool,
        interrupt: Option<&Interrupt>,
    ) -> Result<PermissionApproval, String> {
        let attached = (!from_hook && self.session.mcp_permission_prompt.is_none())
            .then(|| reply[crate::background_sessions::ATTACHED_PERMISSION].as_object())
            .flatten()
            .map(|fields| {
                fields
                    .get("comment")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        match reply["behavior"].as_str() {
        Some("allow")
            if self.session.mcp_permission_prompt.is_some()
                && self.profile_mcp.iter().chain([&self.session.mcp])
                    .find_map(|mcp| mcp.tool_requires_user_interaction(name))
                    .or_else(|| self.ide.as_ref()?.tool_requires_user_interaction(name)) == Some(true) =>
        {
            Err("MCP tool requires user interaction; not supported via --permission-prompt-tool".into())
        }
        Some("allow") => {
            let replacement = match reply.get_mut("updatedInput").map(Value::take) {
                None => None,
                Some(value) if value == *input => None,
                Some(value) if value.is_object() => {
                    Some(harness_tool_input(name, value, &self.session.cwd))
                }
                _ => return Err("SDK host returned invalid tool arguments".into()),
            };
            let updates = if let Some(updates) = reply.get_mut("updatedPermissions") {
                self.session
                    .permissions
                    .validate_sdk_updates(&self.session.cwd, updates)?;
                match updates.take() {
                    Value::Array(updates) => updates,
                    _ => unreachable!("validated updatedPermissions array"),
                }
            } else {
                Vec::new()
            };
            if switch_to_auto.load(std::sync::atomic::Ordering::Relaxed) {
                if interrupt.is_some_and(Interrupt::requested) {
                    return Err("Tool approval interrupted".into());
                }
                if bash_command.is_some_and(|command| self.offers_bash_auto_mode(command)) {
                    let mode = self.session.permissions.set(ClaudePermissionMode::Auto)?;
                    permission_controls::display_mode_change(Ok(mode));
                }
            }
            if let Some(comment) = attached {
                approval_choices::record_attached_reply(false, comment.as_deref());
            }
            Ok(PermissionApproval {
                replacement,
                from_hook,
                updates,
            })
        }
        Some("deny") => {
            if let Some(comment) = attached {
                approval_choices::record_attached_reply(true, comment.as_deref());
            } else if reply["interrupt"] == true
                && let Some(interrupt) = interrupt
            {
                interrupt.request();
            }
            Err(reply["message"]
                .as_str()
                .unwrap_or(if from_hook {
                    "Tool denied by PermissionRequest hook"
                } else {
                    "Tool denied by the SDK host"
                })
                .to_owned())
        }
        _ => Err("SDK host returned an invalid permission decision".into()),
    }
    }

    pub(super) fn no_prompt(&self, options: &AskOptions<'_>) -> String {
        if self.session.deny_unanswered_permissions {
            return options.reason.as_ref().map_or_else(
                || NO_PERMISSION_RESPONDER.to_owned(),
                |reason| format!("{reason}. {NO_PERMISSION_RESPONDER}"),
            );
        }
        options.reason.clone().unwrap_or_else(|| {
            if options.review_rewrite || options.mcp_skill.is_some() {
                "Rewritten tool input requires confirmation".into()
            } else {
                "Tool requires permission, but no permission decision was available".into()
            }
        })
    }

    fn permission_request(
        &self,
        name: &str,
        input: &Value,
        id: &str,
        options: &AskOptions<'_>,
    ) -> Value {
        let mut request = json!({
            "subtype": "can_use_tool",
            "tool_name": name,
            "input": input,
            "tool_use_id": id,
            "permission_suggestions": [],
        });
        if let Some(label) = &options.hook_label {
            request["decision_reason"] = json!(match options.reason.as_deref() {
                Some(reason) if !reason.trim().is_empty() => format!("{label} {reason}"),
                _ => label.to_string(),
            });
        } else if let Some(reason) = &options.reason {
            request["decision_reason"] = json!(reason);
        }
        if let Some(path) = options.blocked_path {
            request["blocked_path"] = json!(path);
        }
        if let Some(agent_id) = &self.agent_id {
            request["agent_id"] = json!(agent_id);
        }
        request
    }
}
