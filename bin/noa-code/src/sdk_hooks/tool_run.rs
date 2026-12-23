use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use noa_code_agent::{Interrupt, ToolInvocation, ToolPreparation, ToolRun, ToolRunMetadata};
use noa_code_core::{ToolOutput, ToolSpec};
use noa_code_tools::{
    ApprovalCountdown, ApprovalRequest, PermissionPhase, PermissionReplacement, RemovalApproval,
    hooks,
};
use serde_json::Value;

use super::permission::AskOptions;
use super::task_callbacks::TaskCallbacks;
use super::tool_hooks::ToolHooks;
use super::{TASK_CALLBACKS, ToolEvent, with_tool_hooks};
use crate::auto_permission::git_amend::CommitObserver;
use crate::print_output::canonical_tool;

struct PromptedCall {
    id: String,
    spec: ToolSpec,
    input: Value,
    interrupt: Option<Interrupt>,
    observed: Arc<Mutex<ToolRunMetadata>>,
    staged: Arc<Mutex<Vec<Value>>>,
    protected: Option<PathBuf>,
    removal: Option<(String, RemovalApproval)>,
    mcp_skill: Option<(String, Option<Arc<AtomicBool>>)>,
    bash_auto_mode: bool,
    host_approved: bool,
    review_after_hook: bool,
    phase: PermissionPhase,
}

impl ToolHooks {
    pub(super) async fn run_tool<'a>(
        &'a self,
        call: ToolInvocation<'a>,
        preparation: &'a ToolPreparation,
        interrupt: Option<&'a Interrupt>,
        run: ToolRun<'a>,
    ) -> (ToolOutput, Option<PathBuf>, ToolRunMetadata) {
        if self.hosts_plan_review(&call.spec.name) {
            let started = Instant::now();
            let output = self
                .review_hosted_plan(call, preparation, interrupt)
                .await
                .unwrap_or_else(ToolOutput::rejected);
            return (
                output,
                None,
                ToolRunMetadata {
                    permission_duration: started.elapsed(),
                    ..ToolRunMetadata::default()
                },
            );
        }
        let run = self.scope_tool_run(&call, preparation, interrupt, run);
        let bash_auto_mode = call.spec.name == "bash"
            && !preparation.approved
            && preparation.input.as_ref().unwrap_or(call.input)["command"]
                .as_str()
                .is_some_and(|command| self.offers_bash_auto_mode(command));
        let file_review = self.reviews_file_edit(&call.spec.name);
        let run: ToolRun<'_> = if file_review {
            Box::pin(noa_code_tools::with_file_review(run))
        } else {
            run
        };
        if !self.intercepts_permissions(&call.spec.name, file_review, bash_auto_mode) {
            let (output, path) = run.await;
            self.apply_permission_updates(&output, &preparation.permission_updates);
            return (output, path, ToolRunMetadata::default());
        }
        let metadata = Arc::new(Mutex::new(ToolRunMetadata::default()));
        let updates = Arc::new(Mutex::new(preparation.permission_updates.clone()));
        let prompt = self.permission_prompt(
            &call,
            preparation,
            interrupt,
            bash_auto_mode,
            (metadata.clone(), updates.clone()),
        );
        let (output, path) = noa_code_tools::with_permission_prompt(prompt, run).await;
        self.apply_permission_updates(&output, &updates.lock().expect("SDK permission updates"));
        let metadata = std::mem::take(&mut *metadata.lock().expect("SDK permission metadata"));
        (output, path, metadata)
    }

    fn scope_tool_run<'a>(
        &'a self,
        call: &ToolInvocation<'a>,
        preparation: &'a ToolPreparation,
        interrupt: Option<&'a Interrupt>,
        run: ToolRun<'a>,
    ) -> ToolRun<'a> {
        let run: ToolRun<'_> = if self.agent_id.is_some() {
            Box::pin(with_tool_hooks(Some(self.clone()), run))
        } else {
            run
        };
        let run: ToolRun<'_> = if preparation.approved
            && !(matches!(call.spec.name.as_str(), "Agent" | "SendMessage")
                && preparation.review_after_hook)
        {
            Box::pin(hooks::with_tool_approval(call.spec.name.clone(), run))
        } else {
            run
        };
        let run: ToolRun<'_> = if matches!(call.spec.name.as_str(), "TaskCreate" | "TaskUpdate") {
            let callbacks = TaskCallbacks {
                hooks: self.clone(),
                tool_use_id: call.id.to_owned(),
                interrupt: interrupt.cloned(),
            };
            Box::pin(TASK_CALLBACKS.scope(callbacks, run))
        } else {
            run
        };
        let shell = matches!(call.spec.name.as_str(), "bash" | "Monitor");
        let commits: Option<Arc<dyn hooks::BashObserver>> =
            (shell && self.session.auto_classifier.is_some()).then(|| {
                Arc::new(CommitObserver {
                    commits: self
                        .session
                        .permissions
                        .git_commits(&self.session.session_id),
                    rules: self.session.rules.clone(),
                }) as Arc<dyn hooks::BashObserver>
            });
        let observer: Option<Arc<dyn hooks::BashObserver>> = if shell {
            Some(Arc::new(
                crate::background_sessions::pull_requests::Observer {
                    tasks: self.session.background.clone(),
                    rules: self.session.rules.clone(),
                    previous: if self.session.background.run_directory().is_some() {
                        commits
                    } else {
                        commits.or_else(hooks::bash_observer)
                    },
                },
            ))
        } else {
            commits
        };
        let run: ToolRun<'_> = if observer.is_some() {
            Box::pin(hooks::with_bash_observer(observer, run))
        } else {
            run
        };
        if call.spec.name == "bash"
            && !self.session.print
            && self.session.approval_terminal
            && self.agent_id.is_none()
        {
            let permissions = self.session.permissions.clone();
            let session = self.session.session_id.clone();
            let id = call.id.to_owned();
            Box::pin(hooks::with_bash_permission_denials(
                move |cwd, command| permissions.record_read_denial(&session, &id, cwd, command),
                run,
            ))
        } else {
            run
        }
    }

    fn reviews_file_edit(&self, tool: &str) -> bool {
        self.agent_id.is_none()
            && matches!(tool, "edit" | "write")
            && (self.session.approval_terminal && !self.session.print
                || self.ide_diffs
                    && self
                        .ide
                        .as_ref()
                        .is_some_and(crate::ide::Session::can_review_diff))
    }

    fn intercepts_permissions(&self, tool: &str, file_review: bool, bash_auto_mode: bool) -> bool {
        let timed_removals = self.session.approval_terminal
            && matches!(tool, "bash" | "Monitor")
            && (self.classifier_mode(tool).is_some()
                || matches!(
                    self.session.permissions.name(),
                    "full" | "bypassPermissions"
                ));
        let mcp_permission_prompt = self.session.mcp_permission_prompt.is_some();
        let needs_permission_interceptor = self.session.permission_host
            || mcp_permission_prompt
            || self
                .session
                .mcp
                .channel_relay()
                .is_some_and(noa_code_tools::mcp::ChannelRelay::available)
            || file_review
            || self.session.deny_unanswered_permissions
            || bash_auto_mode
            || timed_removals
            || self.session.auto_classifier.is_some() && self.classifier_mode(tool).is_some()
            || !self.hooks.permission_request.is_empty()
            || self
                .directories
                .tool_hooks(ToolEvent::Permission)
                .next()
                .is_some();
        needs_permission_interceptor
            && (mcp_permission_prompt
                || self.session.deny_unanswered_permissions
                || matches!(
                    tool,
                    "read"
                        | "write"
                        | "edit"
                        | "bash"
                        | "grep"
                        | "glob"
                        | "Monitor"
                        | "NotebookEdit"
                        | "Skill"
                        | "project_context"
                        | "Agent"
                        | "SendMessage"
                        | "Workflow"
                )
                || tool.starts_with("mcp__"))
    }

    fn permission_prompt(
        &self,
        call: &ToolInvocation<'_>,
        preparation: &ToolPreparation,
        interrupt: Option<&Interrupt>,
        bash_auto_mode: bool,
        (observed, staged): (Arc<Mutex<ToolRunMetadata>>, Arc<Mutex<Vec<Value>>>),
    ) -> impl Fn(ApprovalRequest<'_>, &Value, PermissionPhase) -> noa_code_tools::PermissionReply
    + Send
    + Sync
    + 'static {
        let scope = self.clone();
        let id = call.id.to_owned();
        let spec = call.spec.clone();
        let interrupt = interrupt.cloned();
        let host_approved = preparation.host_approved;
        let review_after_hook = preparation.review_after_hook;
        move |request, input, phase| {
            let protected = match request {
                ApprovalRequest::ProtectedPath(path) => Some(path.to_owned()),
                _ => None,
            };
            let removal = match request {
                ApprovalRequest::CriticalRemoval {
                    reason, approval, ..
                } => Some((reason.to_owned(), approval)),
                _ => None,
            };
            let mcp_skill = match request {
                ApprovalRequest::McpSkill { target, remember } => {
                    Some((target.to_owned(), remember.cloned()))
                }
                _ => None,
            };
            let bash_auto_mode = bash_auto_mode
                && phase == PermissionPhase::Initial
                && matches!(request, ApprovalRequest::Tool { name: "Bash", .. });
            Box::pin(scope.clone().answer_permission_prompt(PromptedCall {
                id: id.clone(),
                spec: spec.clone(),
                input: input.clone(),
                interrupt: interrupt.clone(),
                observed: observed.clone(),
                staged: staged.clone(),
                protected,
                removal,
                mcp_skill,
                bash_auto_mode,
                host_approved,
                review_after_hook,
                phase,
            }))
        }
    }

    async fn answer_permission_prompt(
        self,
        prompted: PromptedCall,
    ) -> Result<Option<PermissionReplacement>, String> {
        let PromptedCall {
            id,
            spec,
            input,
            interrupt,
            observed,
            staged,
            protected,
            removal,
            mcp_skill,
            bash_auto_mode,
            host_approved,
            review_after_hook,
            phase,
        } = prompted;
        let hooks = self;
        let review_rewrite = phase == PermissionPhase::ReviewRewrite || review_after_hook;
        if host_approved
            && protected.is_none()
            && removal.is_none()
            && mcp_skill.is_none()
            && !review_rewrite
        {
            return Ok(None);
        }
        let terminal_only = removal
            .as_ref()
            .is_some_and(|(_, approval)| *approval == RemovalApproval::TerminalOnly);
        if terminal_only && !hooks.session.approval_terminal {
            let (reason, _) = removal.expect("terminal-only removal");
            return Err(format!(
                "{reason}. Interactive terminal approval is required."
            ));
        }
        let countdown = (hooks.session.approval_terminal
            && removal
                .as_ref()
                .is_some_and(|(_, approval)| *approval != RemovalApproval::Prompt))
        .then_some(ApprovalCountdown::CriticalRemoval);
        let name = canonical_tool(&spec.name);
        let started = Instant::now();
        let review =
            if phase == PermissionPhase::AutoReview && !review_rewrite && protected.is_none() {
                hooks
                    .review_auto_call(
                        ToolInvocation {
                            id: &id,
                            spec: &spec,
                            input: &input,
                            batch_size: 1,
                        },
                        interrupt.as_ref(),
                    )
                    .await
            } else {
                None
            };
        let replacement = match review {
            Some(result) => result,
            None => {
                hooks
                    .ask(
                        &spec.name,
                        &id,
                        &input,
                        AskOptions {
                            reason: removal.map(|(reason, _)| reason).or_else(|| {
                                protected
                                    .as_ref()
                                    .map(|path| format!("{} is a protected path", path.display()))
                            }),
                            blocked_path: protected.as_deref(),
                            review_rewrite,
                            bash_auto_mode: bash_auto_mode && !review_rewrite,
                            countdown,
                            terminal_only,
                            mcp_skill: mcp_skill
                                .as_ref()
                                .map(|(target, remember)| (target.as_str(), remember.as_ref())),
                            ..AskOptions::default()
                        },
                        interrupt.as_ref(),
                    )
                    .await
            }
        };
        let mut observed = observed.lock().expect("SDK permission metadata");
        observed.permission_duration += started.elapsed();
        let approval = replacement?;
        if let Some(replacement) = &approval.replacement {
            if !hooks::valid_tool_input(&spec.input_schema, replacement) {
                return Err(format!(
                    "SDK permission callback returned updatedInput that failed schema validation for {name}"
                ));
            }
            observed.updated_input = Some(replacement.clone());
        }
        staged
            .lock()
            .expect("SDK permission updates")
            .extend(approval.updates);
        Ok(approval.replacement.map(|input| PermissionReplacement {
            input,
            from_hook: approval.from_hook,
        }))
    }
}
