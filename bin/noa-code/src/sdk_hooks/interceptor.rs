use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use noa_code_agent::{
    BatchToolCall, HookFeedback, InterceptedToolRun, Interrupt, ToolFeedback, ToolInterceptor,
    ToolInvocation, ToolPreparation, ToolRun,
};
use noa_code_core::{Message, ModelError, ToolDisposition, ToolOutput};
use noa_code_tools::ClaudePermissionMode;
use serde_json::{Value, json};

use super::POST_BATCH;
use super::permission::NO_PERMISSION_RESPONDER;
use super::tool_hooks::ToolHooks;
use super::tool_input::{extract_tool_file_path, sdk_tool_input};
use crate::print_output::canonical_tool;
use crate::tui::approval_choices;

impl ToolInterceptor for ToolHooks {
    fn check_tool_batch(&self) -> Result<(), ModelError> {
        if let Some(tool) = &self.session.mcp_permission_prompt {
            self.session
                .mcp
                .check_permission_prompt_tool(tool)
                .map_err(ModelError::Protocol)?;
        }
        Ok(())
    }

    fn take_context_compaction_request(&self) -> bool {
        !self.session.compaction_disabled
            && self
                .session
                .auto_classifier
                .as_ref()
                .is_some_and(|classifier| {
                    classifier.take_compaction_request()
                        && (self.session.permissions.active_mode()
                            == Some(ClaudePermissionMode::Auto)
                            || self.session.rules.planning()
                                && self.session.rules.reviews_plan_shell())
                })
    }

    fn prepare<'a>(
        &'a self,
        call: ToolInvocation<'a>,
        interrupt: Option<&'a Interrupt>,
    ) -> Pin<Box<dyn Future<Output = ToolPreparation> + Send + 'a>> {
        let (comments, stop_on_deny) = self.terminal_approval_options(&call.spec.name, interrupt);
        Box::pin(async move {
            let started = std::time::Instant::now();
            let call_id = call.id.to_owned();
            let tool_name = call.spec.name.clone();
            let original_input = call.input.clone();
            let _ = self.telemetry.enter_tool_span();
            let (mut preparation, decisions) = approval_choices::collect_decisions(
                comments,
                stop_on_deny,
                Box::pin(self.prepare_call(call, interrupt)),
            )
            .await;
            let wait_duration = started.elapsed();
            preparation.permission_comments = decisions.comments;
            preparation.interrupt_turn = decisions.interrupt_turn;
            if preparation.interrupt_turn
                && preparation.rejection.is_some()
                && let Some(interrupt) = interrupt
            {
                interrupt.request();
            }
            if self.telemetry.is_enabled() {
                let effective_input = preparation.input.as_ref().unwrap_or(&original_input);
                let decision = if preparation.rejection.is_some() {
                    "reject"
                } else {
                    "accept"
                };
                let source = if preparation
                    .rejection
                    .as_deref()
                    .is_some_and(|r| r.contains("hook"))
                {
                    "hook"
                } else if preparation.interrupt_turn {
                    "user_abort"
                } else {
                    "config"
                };
                let perm_mode = self
                    .session
                    .permissions
                    .active_mode()
                    .map_or("default", |mode| mode.name());
                let file_path = extract_tool_file_path(&tool_name, effective_input);
                self.telemetry
                    .record_tool_decision(crate::telemetry::ToolDecisionRecord {
                        tool_use_id: &call_id,
                        tool_name: &tool_name,
                        input: effective_input,
                        decision,
                        source,
                        permission_mode: perm_mode,
                        file_path,
                    });
                if preparation.rejection.is_some() {
                    self.telemetry.clear_tool_span();
                } else {
                    self.tool_prep_state
                        .lock()
                        .expect("tool prep state")
                        .insert(call_id, (wait_duration, source));
                }
            }
            preparation
        })
    }

    fn complete<'a>(
        &'a self,
        call: ToolInvocation<'a>,
        output: &'a ToolOutput,
        elapsed: Duration,
        interrupt: Option<&'a Interrupt>,
    ) -> Pin<Box<dyn Future<Output = ToolFeedback> + Send + 'a>> {
        Box::pin(async move {
            if self.telemetry.is_enabled() {
                let (wait_duration, decision_source) = self
                    .tool_prep_state
                    .lock()
                    .expect("tool prep state")
                    .remove(call.id)
                    .unwrap_or((Duration::ZERO, "config"));
                let file_path = extract_tool_file_path(&call.spec.name, call.input);
                let is_file_text_read = matches!(call.spec.name.as_str(), "read" | "Read")
                    && !output.parts.iter().any(|part| {
                        matches!(
                            part,
                            noa_code_core::ToolResultPart::Image(_)
                                | noa_code_core::ToolResultPart::Pdf(_)
                        )
                    });
                let diff_text = match &output.disposition {
                    ToolDisposition::Completed(Some(val)) => val
                        .get("structuredPatch")
                        .or_else(|| val.get("diff"))
                        .and_then(|v| serde_json::to_string(v).ok()),
                    _ => None,
                };
                self.telemetry
                    .record_tool_result(crate::telemetry::ToolTelemetryRecord {
                        tool_use_id: call.id,
                        tool_name: &call.spec.name,
                        input: call.input,
                        output_content: &output.content,
                        is_error: output.is_error,
                        duration: elapsed,
                        wait_duration,
                        decision: "accept",
                        decision_source,
                        file_path,
                        diff_text: diff_text.as_deref(),
                        is_file_text_read,
                        mcp_server_scope: None,
                    });
                self.telemetry.clear_tool_span();
            }
            self.complete_call(call, output, elapsed, interrupt).await
        })
    }

    fn rejection_notice(&self, id: &str, tool: &str, input: &Value, reason: &str) -> Option<Value> {
        if !self.session.deny_unanswered_permissions {
            return None;
        }
        let kind = if reason.ends_with(NO_PERMISSION_RESPONDER) {
            None
        } else if reason == "denied by Claude Code settings" {
            Some("rule")
        } else if reason.starts_with("Auto mode blocked this action:")
            || reason.starts_with("Plan mode blocked this action:")
        {
            Some("classifier")
        } else {
            return None;
        };
        let unchecked = if let Some(body) = reason.strip_prefix("Auto mode blocked this action: ") {
            if body.starts_with("Classifier unavailable")
                || body.starts_with(
                    "Auto mode could not evaluate this action and is blocking it for safety",
                )
                || body.starts_with("A separate API safety check refused the classifier's request.")
                || body.starts_with("Auto mode classifier transcript exceeded its context window")
            {
                Some("no_verdict")
            } else {
                None
            }
        } else if reason.ends_with(NO_PERMISSION_RESPONDER)
            && self.session.permissions.active_mode() == Some(ClaudePermissionMode::Auto)
            && self.session.auto_classifier.is_none()
        {
            Some("no_check_in_session")
        } else {
            None
        };
        let name = canonical_tool(tool);
        let mut notice = json!({
            "type":"system",
            "subtype":"permission_denied",
            "tool_name":name,
            "tool_use_id":id,
            "tool_input":sdk_tool_input(name, input, &self.session.cwd),
            "message":reason,
        });
        if let Some(kind) = kind {
            notice["decision_reason_type"] = json!(kind);
        }
        if let Some(unchecked) = unchecked {
            notice["auto_mode_unchecked"] = json!(unchecked);
        }
        if let Some(agent_id) = &self.agent_id {
            notice["agent_id"] = json!(agent_id);
        }
        Some(notice)
    }

    fn has_batch_hook(&self) -> bool {
        !self.hooks.post_batch.is_empty()
            || self.directories.turn_hooks(POST_BATCH, "").next().is_some()
    }

    fn complete_batch<'a>(
        &'a self,
        calls: &'a [BatchToolCall],
        results: &'a Message,
        interrupt: Option<&'a Interrupt>,
    ) -> Pin<Box<dyn Future<Output = HookFeedback> + Send + 'a>> {
        Box::pin(self.complete_tool_batch(calls, results, interrupt))
    }

    fn run<'a>(
        &'a self,
        call: ToolInvocation<'a>,
        preparation: &'a ToolPreparation,
        interrupt: Option<&'a Interrupt>,
        run: ToolRun<'a>,
    ) -> InterceptedToolRun<'a> {
        let (comments, stop_on_deny) = self.terminal_approval_options(&call.spec.name, interrupt);
        let run = Box::pin(self.run_tool(call, preparation, interrupt, run));
        Box::pin(async move {
            let ((output, path, mut metadata), decisions) =
                approval_choices::collect_decisions(comments, stop_on_deny, run).await;
            metadata.permission_comments = decisions.comments;
            metadata.interrupt_turn = decisions.interrupt_turn;
            (output, path, metadata)
        })
    }
}
