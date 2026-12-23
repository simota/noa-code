use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use noa_code_core::read_path::{check_read_descriptor_path, open_read_descriptor};

use super::directories::{directory_input, directory_spellings};
use super::{
    Access, ClaudePermissionMode, PermissionRules, WorkspaceReadEntry, canonical_or_requested,
    normalize,
};
use crate::PermissionMode;

impl PermissionRules {
    pub fn permits_read_without_prompt(&self, cwd: &Path, path: &Path) -> bool {
        self.read_tool_access(cwd, path, &canonical_or_requested(path), false) == Access::Allow
    }

    pub fn permits_context_file(&self, path: &Path) -> bool {
        !self.has_read_restrictions()
            || self.read_access(path, &canonical_or_requested(path), false) == Access::Allow
    }

    pub fn blocks_reads_outside_workspace(&self) -> bool {
        self.workspace_reads.is_some()
    }

    pub fn blocks_writes_outside_workspace(&self) -> bool {
        self.workspace_writes.is_some()
    }

    pub fn permits_scheduled_task_update(
        &self,
        cwd: &Path,
        path: &Path,
        mode: PermissionMode,
        protected: &crate::ProtectedPaths,
    ) -> bool {
        self.permits_confirmed_file_update(cwd, path, mode, protected)
    }

    pub fn permits_confirmed_file_update(
        &self,
        cwd: &Path,
        path: &Path,
        mode: PermissionMode,
        protected: &crate::ProtectedPaths,
    ) -> bool {
        let actual = canonical_or_requested(path);
        self.sandbox_mode(mode) != PermissionMode::ReadOnly
            && !protected.covers(path)
            && !protected.covers(&actual)
            && self.file_changes_with_hook(cwd, path, &actual, true, true) == Access::Allow
    }

    pub fn open_workspace_file(
        &self,
        cwd: &Path,
        path: &Path,
        launch_roots: &[(PathBuf, PathBuf)],
    ) -> io::Result<(File, PathBuf)> {
        self.open_scoped_read(cwd, path, launch_roots, None, false)
            .map(|(file, entry)| (file, entry.requested))
    }

    pub fn open_worktree_file(&self, cwd: &Path, path: &Path) -> io::Result<(File, PathBuf)> {
        let worktree = self
            .worktree()
            .filter(|worktree| cwd.starts_with(worktree))
            .ok_or(io::ErrorKind::PermissionDenied)?;
        self.open_scoped_read(cwd, path, &[], Some(worktree), false)
            .map(|(file, entry)| (file, entry.requested))
    }

    pub(crate) fn open_workspace_entry(
        &self,
        cwd: &Path,
        path: &Path,
        launch_roots: &[(PathBuf, PathBuf)],
    ) -> io::Result<(File, WorkspaceReadEntry)> {
        self.open_scoped_read(cwd, path, launch_roots, None, true)
    }

    pub(crate) fn resolve_workspace_entry(
        &self,
        cwd: &Path,
        path: &Path,
        launch_roots: &[(PathBuf, PathBuf)],
    ) -> io::Result<WorkspaceReadEntry> {
        self.resolve_scoped_read(cwd, path, launch_roots, None, true)
    }

    pub fn resolve_workspace_path(
        &self,
        cwd: &Path,
        path: &Path,
        launch_roots: &[(PathBuf, PathBuf)],
    ) -> io::Result<PathBuf> {
        self.resolve_scoped_read(cwd, path, launch_roots, self.worktree(), true)
            .map(|entry| entry.actual)
    }

    fn open_scoped_read(
        &self,
        cwd: &Path,
        path: &Path,
        launch_roots: &[(PathBuf, PathBuf)],
        only: Option<&Path>,
        include_directories: bool,
    ) -> io::Result<(File, WorkspaceReadEntry)> {
        let entry = self.resolve_scoped_read(cwd, path, launch_roots, only, include_directories)?;
        let file = open_read_descriptor(&entry.actual)?;
        let opened = file.metadata()?;
        let current =
            self.resolve_scoped_read(cwd, path, launch_roots, only, include_directories)?;
        if opened.dev() != entry.metadata.dev()
            || opened.ino() != entry.metadata.ino()
            || opened.dev() != current.metadata.dev()
            || opened.ino() != current.metadata.ino()
            || entry.actual != current.actual
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        check_read_descriptor_path(&file, &entry.actual)?;
        Ok((file, entry))
    }

    fn resolve_scoped_read(
        &self,
        cwd: &Path,
        path: &Path,
        launch_roots: &[(PathBuf, PathBuf)],
        only: Option<&Path>,
        include_directories: bool,
    ) -> io::Result<WorkspaceReadEntry> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let requested = normalize(&directory_input(cwd, path)?);
        let additional = if only.is_some() {
            Vec::new()
        } else {
            self.additional_directories()
        };
        let within = |path: &Path| {
            std::iter::once(only.unwrap_or(cwd))
                .chain(additional.iter().map(PathBuf::as_path))
                .any(|root| {
                    path.starts_with(root) && root.canonicalize().is_ok_and(|dir| dir == root)
                })
        };
        let permitted_request = || {
            within(&requested)
                || launch_roots.iter().any(|(given, approved)| {
                    additional.contains(approved)
                        && directory_input(cwd, given).is_ok_and(|root| {
                            let root = normalize(&root);
                            requested.starts_with(&root)
                                && root
                                    .canonicalize()
                                    .is_ok_and(|resolved| resolved == *approved)
                        })
                })
        };
        if !permitted_request() {
            return Err(denied());
        }
        let actual = requested.canonicalize()?;
        if !within(&actual) {
            return Err(denied());
        }
        let metadata = fs::symlink_metadata(&actual)?;
        let directory = metadata.is_dir();
        if !(metadata.is_file() || include_directories && directory)
            || self.read_access(&requested, &actual, directory) != Access::Allow
        {
            return Err(denied());
        }
        if requested != actual
            && self.any_rule_set(|rules| {
                rules
                    .read
                    .paths
                    .iter()
                    .any(|rule| rule.access != Access::Allow)
            })
            && directory_spellings(requested.clone())?
                .iter()
                .any(|spelling| self.read_access(spelling, &actual, directory) != Access::Allow)
        {
            return Err(denied());
        }
        Ok(WorkspaceReadEntry {
            requested,
            actual,
            metadata,
        })
    }

    pub(crate) fn read_access(&self, requested: &Path, actual: &Path, directory: bool) -> Access {
        if let Some(root) = &self.workspace_reads
            && !self.in_workspace(root, requested, actual)
        {
            return Access::Deny;
        }
        self.apply_prompt_mode(self.file_access(|rules| &rules.read, requested, actual, directory))
    }

    pub(crate) fn read_tool_access(
        &self,
        cwd: &Path,
        requested: &Path,
        actual: &Path,
        directory: bool,
    ) -> Access {
        self.read_tool_access_with_hook(cwd, requested, actual, directory, false)
    }

    pub(crate) fn read_tool_access_with_hook(
        &self,
        cwd: &Path,
        requested: &Path,
        actual: &Path,
        directory: bool,
        hook_approved: bool,
    ) -> Access {
        if let Some(root) = &self.restricted_file_root
            && !self.in_workspace(root, requested, actual)
        {
            return self.eval_read_access(requested, actual, directory);
        }
        let rule = self.read_access(requested, actual, directory);
        if rule != Access::Allow || !self.check_read_scope() {
            return rule;
        }
        if hook_approved
            || self.in_workspace(cwd, requested, actual)
            || self.file_allow(|rules| &rules.read, requested, actual, directory)
        {
            Access::Allow
        } else {
            self.apply_prompt_mode(Access::Ask)
        }
    }

    pub(crate) fn uses_eval_read_scope(&self, requested: &Path, actual: &Path) -> bool {
        !self.eval_read_grants.paths.is_empty()
            && self
                .restricted_file_root
                .as_ref()
                .is_some_and(|root| !self.in_workspace(root, requested, actual))
    }

    pub(crate) fn eval_read_access(
        &self,
        requested: &Path,
        actual: &Path,
        directory: bool,
    ) -> Access {
        let cli = self.cli_grants(self.only_managed_permission_rules());
        if !cli
            .read
            .explicitly_allows(requested, actual, directory, None)
            || !self
                .eval_read_grants
                .explicitly_allows(requested, actual, directory, None)
        {
            return Access::Deny;
        }
        self.read_access(requested, actual, directory)
    }

    pub(crate) fn open_eval_read(&self, requested: &Path, actual: &Path) -> io::Result<File> {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        if requested.canonicalize()? != actual
            || self.eval_read_access(requested, actual, false) != Access::Allow
        {
            return Err(denied());
        }
        let metadata = actual.symlink_metadata()?;
        if !metadata.is_file() {
            return Err(denied());
        }
        let file = open_read_descriptor(actual)?;
        let opened = file.metadata()?;
        if !opened.is_file()
            || opened.dev() != metadata.dev()
            || opened.ino() != metadata.ino()
            || requested.canonicalize()? != actual
        {
            return Err(denied());
        }
        check_read_descriptor_path(&file, actual)?;
        Ok(file)
    }

    pub(crate) fn check_read_scope(&self) -> bool {
        self.active_mode()
            .is_some_and(|mode| mode != ClaudePermissionMode::BypassPermissions)
    }

    pub(crate) fn file_changes(
        &self,
        cwd: &Path,
        requested: &Path,
        actual: &Path,
        write: bool,
    ) -> Access {
        self.file_changes_with_hook(cwd, requested, actual, write, false)
    }

    pub(crate) fn file_changes_with_hook(
        &self,
        cwd: &Path,
        requested: &Path,
        actual: &Path,
        write: bool,
        hook_approved: bool,
    ) -> Access {
        self.file_changes_with_memory(cwd, requested, actual, write, hook_approved, false)
    }

    pub(crate) fn file_changes_with_memory(
        &self,
        cwd: &Path,
        requested: &Path,
        actual: &Path,
        write: bool,
        hook_approved: bool,
        memory_approved: bool,
    ) -> Access {
        if self.planning() || !self.worktree_allows_write(requested, actual) {
            return Access::Deny;
        }
        let scratch_approved = memory_approved || self.in_job_tmp(requested, actual);
        if [&self.workspace_reads, &self.restricted_file_root]
            .into_iter()
            .flatten()
            .any(|root| !self.in_workspace(root, requested, actual))
            || !scratch_approved
                && self
                    .workspace_writes
                    .as_ref()
                    .is_some_and(|root| !self.in_workspace(root, requested, actual))
        {
            return Access::Deny;
        }
        let (rule, preapproved) = self.file_change_rule(requested, actual, write);
        if rule != Access::Allow || hook_approved || preapproved || scratch_approved {
            return self.apply_prompt_mode(rule);
        }
        let mode = match self.active_mode() {
            Some(ClaudePermissionMode::Manual | ClaudePermissionMode::DontAsk) => Access::Ask,
            Some(ClaudePermissionMode::AcceptEdits | ClaudePermissionMode::Auto)
                if !self.in_workspace(cwd, requested, actual) =>
            {
                Access::Ask
            }
            _ => Access::Allow,
        };
        self.apply_prompt_mode(rule.max(mode))
    }

    pub(crate) fn plan_read(&self, path: &Path) -> Access {
        self.apply_prompt_mode(self.file_access(|rules| &rules.read, path, path, false))
    }

    pub fn permits_plan_review(&self, path: &Path) -> Result<(), &'static str> {
        if self.plan_read(path) == Access::Deny {
            Err("The plan file is blocked by the active read permissions.")
        } else {
            Ok(())
        }
    }

    pub(crate) fn plan_write(&self, path: &Path, write: bool) -> Access {
        self.apply_prompt_mode(self.file_change_rule(path, path, write).0)
    }

    pub(crate) fn change_requires_confirmation(
        &self,
        requested: &Path,
        actual: &Path,
        write: bool,
    ) -> bool {
        self.apply_prompt_mode(self.file_change_rule(requested, actual, write).0) == Access::Ask
    }

    pub(crate) fn notebook_access(&self) -> Access {
        self.apply_prompt_mode(self.rule_access(|rules| rules.notebook))
    }

    pub(super) fn file_change_rule(
        &self,
        requested: &Path,
        actual: &Path,
        write: bool,
    ) -> (Access, bool) {
        let worktree = self.worktree_paths.as_deref();
        self.with_rule_sets(|sets| {
            let mut access = Access::Allow;
            let mut preapproved = false;
            for rules in sets {
                access = access.max(rules.read.access(requested, actual, false, worktree));
                for files in std::iter::once(&rules.edit).chain(write.then_some(&rules.write)) {
                    access = access.max(files.access(requested, actual, false, worktree));
                    preapproved |= files.explicitly_allows(requested, actual, false, worktree);
                }
            }
            (access, preapproved)
        })
    }

    pub(crate) fn can_approve_external_changes(&self) -> bool {
        self.active_mode().is_some()
    }

    pub(crate) fn read_may_ask(&self) -> bool {
        self.check_read_scope()
            || self.any_rule_set(|rules| {
                rules.read.whole == Access::Ask
                    || rules
                        .read
                        .paths
                        .iter()
                        .any(|rule| rule.access == Access::Ask)
            })
    }
}
