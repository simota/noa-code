use std::io;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use noa_code_core::{ToolContext, ToolOutput};
use serde_json::Value;

use crate::ApprovalRequest;
use crate::memory::{self, MemoryDirectory};
use crate::permissions::Access;
use crate::read_state::{self, FileStamp};

use super::input::ChangeInput;
use super::install::{existing_text, install_change};
use super::line_endings::new_file_uses_crlf;
use super::target::can_review_creation;
use super::{
    ChangeKind, FILE_CHANGES, FILE_PROPOSAL, FILE_REVIEW_ENABLED, FileChange, FileProposal,
    MAX_FILE_REVIEW_BYTES, Target,
};

impl FileChange {
    pub(super) async fn change(
        &self,
        input: Value,
        cx: &ToolContext,
    ) -> Result<(ToolOutput, PathBuf), ToolOutput> {
        let name = self.kind.approval_name();
        let hook_approved = crate::hooks::tool_approved(self.kind.tool());
        let memory = memory::current();
        let read_state = read_state::current();
        let mut args = ChangeInput::parse(self.kind, input.clone())?;
        let mut target = self.target(cx, args.path(), hook_approved, memory.as_ref())?;
        let scoped_protection = target.protected && crate::approval::has_permission_prompt();
        let mut review = self.proposed_change(cx, &input, &target);
        let replacement = if scoped_protection {
            None
        } else {
            FILE_PROPOSAL
                .scope(
                    review.clone(),
                    target.access.check_input(
                        self.approve,
                        ApprovalRequest::Tool {
                            name,
                            target: &target.requested.to_string_lossy(),
                        },
                        &input,
                    ),
                )
                .await?
        };
        let approved = target.access == Access::Ask || scoped_protection;
        let input = if let Some(replacement) = replacement {
            review = None;
            let mut input = replacement.input;
            args = ChangeInput::parse(self.kind, input.clone())?;
            target = self.target(cx, args.path(), hook_approved, memory.as_ref())?;
            if replacement.from_hook && self.rewrite_needs_confirmation(&target) {
                review = self.proposed_change(cx, &input, &target);
                let amended = FILE_PROPOSAL
                    .scope(
                        review.clone(),
                        crate::approval::confirm_rewrite(
                            ApprovalRequest::Tool {
                                name,
                                target: &target.requested.to_string_lossy(),
                            },
                            &input,
                        ),
                    )
                    .await?;
                if let Some(amended) = amended {
                    review = None;
                    args = ChangeInput::parse(self.kind, amended.clone())?;
                    target = self.target(cx, args.path(), hook_approved, memory.as_ref())?;
                    input = amended;
                }
            }
            input
        } else {
            input
        };
        if target.protected
            && let Some((revised, revised_target)) = Box::pin(self.confirm_protected_path(
                cx,
                &input,
                &args,
                &target,
                hook_approved,
                memory.as_ref(),
            ))
            .await?
        {
            args = revised;
            target = revised_target;
        }
        let checkpoint = crate::checkpoints::current();
        let policy = self.clone();
        let requested = target.requested.clone();
        let working = ToolContext {
            cwd: cx.cwd.clone(),
        };
        let (mut output, actual, previous) = tokio::task::spawn_blocking(move || {
            let _mutating = FILE_CHANGES
                .lock()
                .map_err(|_| ToolOutput::error("file change lock is poisoned"))?;
            let mut current =
                policy.target(&working, args.path(), hook_approved, memory.as_ref())?;
            if current.actual != target.actual || current.protected != target.protected {
                return Err(ToolOutput::rejected(
                    "File target changed during permission review.",
                ));
            }
            if current.access == Access::Ask && !approved {
                return Err(ToolOutput::rejected(
                    "File permission changed during review.",
                ));
            }
            current.review = review.filter(|review| review.accepted.get().is_some());
            let previous = policy
                .feedback
                .as_ref()
                .filter(|_| current.plan.is_none())
                .and_then(|feedback| {
                    feedback.read_before_change(&current.requested, &current.actual, &working)
                });
            let read_state = read_state.as_ref().filter(|_| current.plan.is_none());
            let (output, path) = install_change(
                &policy,
                &working.cwd,
                args,
                current,
                checkpoint.as_ref(),
                read_state,
                memory.as_ref(),
            )?;
            Ok::<_, ToolOutput>((output, path, previous))
        })
        .await
        .map_err(|error| ToolOutput::error(format!("file operation failed: {error}")))??;
        if output.plan_update.is_none()
            && let Some(feedback) = &self.feedback
        {
            output.diagnostics = feedback
                .diagnostics(&requested, &actual, previous.as_deref(), cx)
                .await
                .map(Box::new);
        }
        Ok((output, actual))
    }

    fn rewrite_needs_confirmation(&self, target: &Target) -> bool {
        !target.protected
            && target.access == Access::Ask
            && (target.plan.is_some()
                || self.rules.change_requires_confirmation(
                    &target.requested,
                    &target.actual,
                    self.kind == ChangeKind::Write,
                )
                || self.kind == ChangeKind::Notebook && self.rules.notebook_access() == Access::Ask)
    }

    async fn confirm_protected_path(
        &self,
        cx: &ToolContext,
        input: &Value,
        args: &ChangeInput,
        target: &Target,
        hook_approved: bool,
        memory: Option<&MemoryDirectory>,
    ) -> Result<Option<(ChangeInput, Target)>, ToolOutput> {
        let rejected = || format!("{}: protected path requires approval", args.path());
        if self.rules.prompts_disabled() {
            return Err(ToolOutput::rejected(rejected()));
        }
        let Some(replacement) = crate::approval::request_input(
            self.approve,
            ApprovalRequest::ProtectedPath(&target.actual),
            input,
            rejected,
        )
        .await?
        else {
            return Ok(None);
        };
        let revised = ChangeInput::parse(self.kind, replacement.input)?;
        let revised_target = self.target(cx, revised.path(), hook_approved, memory)?;
        if revised_target.requested != target.requested || revised_target.actual != target.actual {
            return Err(ToolOutput::rejected(
                "A protected path approval cannot change the file target.",
            ));
        }
        Ok(Some((revised, revised_target)))
    }

    fn proposed_change(
        &self,
        cx: &ToolContext,
        input: &Value,
        target: &Target,
    ) -> Option<Arc<FileProposal>> {
        if !FILE_REVIEW_ENABLED.try_with(|()| true).unwrap_or(false)
            || target.access != Access::Ask
            || target.protected
            || target.plan.is_some()
            || target.memory
            || self.kind == ChangeKind::Notebook
            || crate::notebook::is_notebook(&target.actual)
        {
            return None;
        }
        let args = ChangeInput::parse(self.kind, input.clone()).ok()?;
        let (before, stamp, crlf) =
            match self
                .rules
                .open_workspace_file(&cx.cwd, &target.requested, &[])
            {
                Ok((file, _)) => {
                    let metadata = file.metadata().ok()?;
                    if metadata.len() > MAX_FILE_REVIEW_BYTES {
                        return None;
                    }
                    let stamp = FileStamp::new(&metadata);
                    let (_, crlf, before) =
                        existing_text(&target.actual, &metadata, &stamp, true).ok()?;
                    (before?, Some(stamp), crlf)
                }
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && self.kind == ChangeKind::Write
                        && can_review_creation(
                            &self.rules,
                            &cx.cwd,
                            &target.requested,
                            &target.actual,
                        ) =>
                {
                    (
                        String::new(),
                        None,
                        new_file_uses_crlf(self, &cx.cwd, &target.requested, &target.actual, &args),
                    )
                }
                Err(_) => return None,
            };
        let (after, _) = args
            .content(&target.actual, Some(before.clone()), false, crlf)
            .ok()?;
        if after.len() as u64 > MAX_FILE_REVIEW_BYTES {
            return None;
        }
        Some(Arc::new(FileProposal {
            path: target.actual.clone(),
            requested: target.requested.clone(),
            before,
            after,
            stamp,
            accepted: OnceLock::new(),
        }))
    }
}
