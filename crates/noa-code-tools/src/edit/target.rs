use std::io;
use std::path::{Path, PathBuf};

use noa_code_core::{ToolContext, ToolOutput};

use crate::memory::MemoryDirectory;
use crate::permissions::Access;
use crate::{PermissionMode, PermissionRules, PlanFile, resolve};

use super::{ChangeKind, FileChange, Target};

impl FileChange {
    pub(super) fn target(
        &self,
        cx: &ToolContext,
        path: &str,
        hook_approved: bool,
        memory: Option<&MemoryDirectory>,
    ) -> Result<Target, ToolOutput> {
        if !self.rules.permits_tool(self.kind.tool()) {
            return Err(ToolOutput::rejected("denied by Claude Code settings"));
        }
        let write = self.kind == ChangeKind::Write;
        let requested = resolve(cx, path);
        let plan = self
            .plan
            .as_deref()
            .and_then(PlanFile::draft)
            .filter(|plan| {
                self.mode != PermissionMode::ReadOnly
                    && self.kind != ChangeKind::Notebook
                    && self.rules.planning()
                    && plan.path() == requested
            });
        if self.rules.sandbox_mode(self.mode) == PermissionMode::ReadOnly && plan.is_none() {
            return Err(ToolOutput::rejected(
                "file changes are disabled in read-only mode",
            ));
        }
        if let Some(plan) = &plan {
            plan.check_path()
                .map_err(|error| ToolOutput::error(format!("{path}: {error}")))?;
        }
        let memory_target = memory
            .filter(|_| self.kind != ChangeKind::Notebook)
            .and_then(|memory| memory.target(&requested));
        let actual = memory_target
            .clone()
            .map_or_else(|| canonical_target(&requested), Ok)
            .map_err(|error| ToolOutput::error(format!("{path}: {error}")))?;
        let memory_approved = memory_target.is_some()
            && memory.is_some_and(|memory| memory.preapproves(&self.rules, &cx.cwd, &actual));
        let plan = plan.filter(|_| requested == actual);
        if plan.is_none() {
            self.rules
                .read_access(&requested, &actual, false)
                .reject_denial()?;
        }
        let mut access = if plan.is_some() {
            self.rules.plan_write(&actual, write)
        } else {
            self.rules.file_changes_with_memory(
                &cx.cwd,
                &requested,
                &actual,
                write,
                hook_approved,
                memory_approved,
            )
        };
        if self.kind == ChangeKind::Notebook {
            access = access.max(self.rules.notebook_access());
        }
        access.reject_denial()?;
        if self.rules.sandbox_mode(self.mode) == PermissionMode::WorkspaceWrite
            && !self.rules.can_approve_external_changes()
            && !memory_approved
        {
            let cwd = if self.rules.additional_directories().is_empty() {
                cx.cwd
                    .canonicalize()
                    .map_err(|error| ToolOutput::error(format!("{path}: {error}")))?
            } else {
                cx.cwd.clone()
            };
            if !self.rules.contains_workspace_path(&cwd, &actual) {
                return Err(ToolOutput::rejected(format!(
                    "{path}: outside the workspace"
                )));
            }
        }
        let protected = self.protected.covers(&requested) || self.protected.covers(&actual);
        Ok(Target {
            requested,
            actual,
            plan,
            access,
            protected,
            memory: memory_target.is_some(),
            memory_approved,
            review: None,
        })
    }
}

pub(super) fn can_review_creation(
    rules: &PermissionRules,
    cwd: &Path,
    requested: &Path,
    actual: &Path,
) -> bool {
    rules.contains_workspace_path(cwd, actual)
        && rules.read_tool_access(cwd, requested, actual, false) == Access::Allow
        && canonical_target(requested).is_ok_and(|path| path == actual)
        && std::fs::symlink_metadata(actual)
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

fn canonical_target(path: &Path) -> io::Result<PathBuf> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => path.canonicalize(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let name = path.file_name().ok_or(error)?;
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("file has no parent directory"))?;
            Ok(parent.canonicalize()?.join(name))
        }
        Err(error) => Err(error),
    }
}
