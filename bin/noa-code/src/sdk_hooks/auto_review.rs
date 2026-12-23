use std::path::{Path, PathBuf};

use noa_code_agent::{Interrupt, ToolInvocation};
use noa_code_core::Message;
use noa_code_tools::{ApprovalCountdown, ClaudePermissionMode, hooks};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use super::concurrent::until_interrupted;
use super::output::event;
use super::permission::{AUTO_PROMPT_TIMEOUT, AskOptions, PermissionApproval};
use super::tool_dispatch::ToolHookAnswer;
use super::tool_hooks::ToolHooks;
use super::tool_input::sdk_tool_input;
use super::{PERMISSION_DENIED, ToolEvent};
use crate::auto_permission::{BlockLimit, ReviewOptions, ReviewedAction, Verdict};
use crate::print_output::canonical_tool;

impl ToolHooks {
    pub(crate) async fn subagent_report_warning(
        &self,
        cwd: &Path,
        kind: &str,
        messages: &[Message],
        report: &str,
        interrupt: Option<&Interrupt>,
    ) -> Option<String> {
        let auto = || self.session.permissions.active_mode() == Some(ClaudePermissionMode::Auto);
        if !auto() {
            return None;
        }
        let verdict = if let Some(classifier) = &self.session.auto_classifier {
            let review = classifier.review_subagent_report(cwd, kind, messages, report);
            until_interrupted(interrupt, review).await
        } else {
            None
        };
        if !auto() {
            return None;
        }
        match verdict {
            Some(Verdict::Allow) => None,
            Some(Verdict::Deny(reason)) => Some(format!(
                "Security warning: Auto mode flagged this subagent's work or report. Verify it before acting. Classifier reason: {reason}"
            )),
            Some(Verdict::Refused) => Some(
                "Security warning: A safety check refused the review of this subagent's report. Verify the work before acting.".into()
            ),
            _ => Some(
                "Auto mode could not review this subagent's report. Verify its work before acting.".into()
            ),
        }
    }

    pub(super) fn offers_bash_auto_mode(&self, command: &str) -> bool {
        self.agent_id.is_none()
            && !self.session.print
            && self.session.approval_terminal
            && !self.session.permission_host
            && self.session.auto_classifier.is_some()
            && self.session.rules.permits_bash_auto_mode_switch(command)
    }

    pub(super) fn classifier_mode(&self, tool: &str) -> Option<ClaudePermissionMode> {
        self.session.permissions.active_mode().filter(|mode| {
            *mode == ClaudePermissionMode::Auto
                || *mode == ClaudePermissionMode::Plan
                    && self.session.rules.reviews_plan_shell()
                    && matches!(tool, "bash" | "Monitor" | "SendMessage")
        })
    }

    pub(super) async fn review_auto_call(
        &self,
        call: ToolInvocation<'_>,
        interrupt: Option<&Interrupt>,
    ) -> Option<Result<PermissionApproval, String>> {
        let classifier = self.session.auto_classifier.as_ref()?;
        let mode = self.classifier_mode(&call.spec.name)?;
        let plan = mode == ClaudePermissionMode::Plan;
        let still_reviewing = || self.classifier_mode(&call.spec.name) == Some(mode);
        let can_prompt = !self.session.rules.prompts_disabled()
            && (self.session.approval_terminal
                || self.session.mcp_permission_prompt.is_some()
                || self.session.permission_host && self.session.host.is_some());
        let mut fallback = if can_prompt && !plan {
            let lock = self.session.auto_fallback.lock();
            let Some(mut fallback) = until_interrupted(interrupt, lock).await else {
                return Some(Err("Tool approval interrupted".into()));
            };
            if !still_reviewing() {
                return None;
            }
            if fallback.paused {
                let approval = self
                    .ask_auto_review(
                        &call,
                        "Auto mode is paused after repeated classifier blocks".into(),
                        false,
                        interrupt,
                    )
                    .await;
                if approval.is_ok() {
                    fallback.allow();
                }
                return Some(approval);
            }
            Some(fallback)
        } else {
            None
        };
        let name = canonical_tool(&call.spec.name);
        let shell_cwd = self.reviewed_shell_directory(name);
        let cwd = shell_cwd.as_deref().unwrap_or(&self.session.cwd);
        let canonical = sdk_tool_input(name, call.input, cwd);
        let action =
            (!plan && !self.session.print && self.agent_id.is_none()).then(|| ReviewedAction {
                cwd: cwd.to_owned(),
                tool: call.spec.clone(),
                input: call.input.clone(),
                server: self.session.mcp.tool_provenance(&call.spec.name),
            });
        let approved = action.as_ref().is_some_and(|action| {
            self.session
                .permissions
                .take_auto_approval(&self.session.session_id, action)
        });
        let session_commits = self
            .session
            .permissions
            .git_commits(&self.session.session_id);
        let evaluation = classifier.review(
            cwd,
            name,
            &canonical,
            ReviewOptions {
                approved_retry: approved,
                shell_rules: Some(&self.session.rules),
                session_commits: Some(&session_commits),
            },
        );
        let Some(verdict) = until_interrupted(interrupt, evaluation).await else {
            return Some(Err("Tool approval interrupted".into()));
        };
        if !still_reviewing() {
            return None;
        }
        let (reason, retry_allowed) = match verdict {
            Verdict::Allow => {
                if let Some(fallback) = &mut fallback {
                    fallback.allow();
                }
                return Some(Ok(PermissionApproval::default()));
            }
            Verdict::Deny(reason) => {
                if let Some(fallback) = &mut fallback
                    && let Some(limit) = fallback.deny()
                    && let Some(approval) = self
                        .ask_after_block_limit(&call, limit, &reason, interrupt)
                        .await
                {
                    if approval.is_ok() {
                        fallback.allow();
                    }
                    return Some(approval);
                }
                if let Some(action) = action {
                    self.record_auto_denial(action, call.id, name, cwd, &reason);
                }
                (reason, true)
            }
            Verdict::ContextOverflow => {
                if !self.session.compaction_disabled && classifier.request_compaction() {
                    (
                        format!("{name} was not reviewed and did not run because the conversation is too long for the classifier. The system will try to compact the conversation before the next request. If the action is still needed, reissue it for review."),
                        false,
                    )
                } else if can_prompt {
                    return Some(
                        self.ask_auto_review(&call, if self.session.compaction_disabled {
                            "Auto mode classifier transcript exceeded its context window. Approve this action manually."
                        } else {
                            "Auto mode classifier transcript exceeded its context window. Approve this action manually or use /compact."
                        }.into(), false, interrupt)
                            .await,
                    );
                } else {
                    ("Auto mode classifier transcript exceeded its context window".into(), false)
                }
            }
            Verdict::Unavailable => ("Classifier unavailable".into(), false),
            Verdict::Refused => (
                "A separate API safety check refused the classifier's request. Continue with other actions rather than retrying this call.".into(),
                false,
            ),
            Verdict::Indeterminate => (
                "Auto mode could not evaluate this action and is blocking it for safety".into(),
                false,
            ),
        };
        drop(fallback);
        Some(Err(self
            .auto_denial_message(call, cwd, &reason, (plan, retry_allowed), interrupt)
            .await))
    }

    fn reviewed_shell_directory(&self, name: &str) -> Option<PathBuf> {
        matches!(name, "Bash" | "Monitor")
            .then(hooks::shell_directory)
            .flatten()
            .and_then(|directory| directory.current())
            .filter(|path| {
                self.session
                    .rules
                    .change_directory_target(&self.session.cwd, path)
                    .is_ok_and(|allowed| allowed == *path)
            })
    }

    fn record_auto_denial(
        &self,
        action: ReviewedAction,
        id: &str,
        name: &str,
        cwd: &Path,
        reason: &str,
    ) {
        if name == "Bash"
            && let Some(command) = action.input["command"].as_str()
        {
            self.session
                .permissions
                .record_read_denial(&self.session.session_id, id, cwd, command);
        }
        self.session.permissions.record_auto_denial(
            &self.session.session_id,
            id,
            name,
            reason,
            action,
        );
    }

    async fn auto_denial_message(
        &self,
        call: ToolInvocation<'_>,
        cwd: &Path,
        reason: &str,
        (plan, retry_allowed): (bool, bool),
        interrupt: Option<&Interrupt>,
    ) -> String {
        let mut input = self.tool_input(PERMISSION_DENIED, &call);
        input["cwd"] = json!(cwd.to_string_lossy());
        input["reason"] = json!(reason);
        let retry = self.permission_denied_hook(call, input, interrupt).await;
        let mode = if plan { "Plan mode" } else { "Auto mode" };
        let mut message = format!("{mode} blocked this action: {reason}");
        if retry_allowed && retry {
            message.push_str("\nThe PermissionDenied hook says you may retry this tool call.");
        }
        message
    }

    async fn permission_denied_hook(
        &self,
        call: ToolInvocation<'_>,
        input: Value,
        interrupt: Option<&Interrupt>,
    ) -> bool {
        let hooks = self.clone();
        let (id, spec, args, batch_size) = (
            call.id.to_owned(),
            call.spec.clone(),
            call.input.clone(),
            call.batch_size,
        );
        let interrupt = interrupt.cloned();
        let mut isolated = JoinSet::new();
        isolated.spawn(async move {
            let call = ToolInvocation {
                id: &id,
                spec: &spec,
                input: &args,
                batch_size,
            };
            hooks
                .invoke_tool_hooks(ToolEvent::Denied, &call, &input, interrupt.as_ref())
                .await
        });
        let answers = match isolated
            .join_next()
            .await
            .expect("one permission denial dispatcher")
        {
            Ok(Ok(Some(answers))) => answers,
            Ok(Ok(None)) => return false,
            Ok(Err(error)) => {
                self.emit_notice(event(
                    "warning",
                    format!("{PERMISSION_DENIED} hook failed: {error}"),
                ));
                return false;
            }
            Err(_) => {
                self.emit_notice(event(
                    "warning",
                    format!("{PERMISSION_DENIED} hook dispatcher failed"),
                ));
                return false;
            }
        };
        let mut retry = false;
        for answer in answers {
            match answer {
                ToolHookAnswer::Output(output, _) if output["async"] != true => {
                    retry |= output["hookSpecificOutput"]["retry"] == true;
                }
                ToolHookAnswer::Warning { notice, .. } => self.emit_notice(notice),
                _ => {}
            }
        }
        retry
    }

    async fn ask_auto_review(
        &self,
        call: &ToolInvocation<'_>,
        reason: String,
        countdown: bool,
        interrupt: Option<&Interrupt>,
    ) -> Result<PermissionApproval, String> {
        self.ask(
            &call.spec.name,
            call.id,
            call.input,
            AskOptions {
                reason: Some(reason),
                countdown: countdown.then_some(ApprovalCountdown::AutoReview),
                ..AskOptions::default()
            },
            interrupt,
        )
        .await
    }

    async fn ask_after_block_limit(
        &self,
        call: &ToolInvocation<'_>,
        limit: BlockLimit,
        reason: &str,
        interrupt: Option<&Interrupt>,
    ) -> Option<Result<PermissionApproval, String>> {
        let summary = match limit {
            BlockLimit::Consecutive => "3 consecutive classifier blocks",
            BlockLimit::Total => "20 classifier blocks in this session",
        };
        let countdown = limit == BlockLimit::Consecutive && self.session.approval_terminal;
        let approval = self
            .ask_auto_review(
                call,
                format!("Auto mode paused after {summary}. {reason}"),
                countdown,
                interrupt,
            )
            .await;
        match approval {
            Err(error) if countdown && error == AUTO_PROMPT_TIMEOUT => None,
            approval => Some(approval),
        }
    }
}
