use std::ffi::OsStr;
use std::io;
use std::path::Path;

use super::command::{git, success};
use super::filters::neutralize_checkout_filters;
use super::identity::{checkout_identity, git_directory_identity};
use super::inventory::{directory, registration, revision, verify_location, worktree_list};
use super::recorded::{RecordedBinding, RecordedCheckout};
use super::repository::Repository;

impl RecordedCheckout {
    pub(crate) fn background(root: &Path, name: &str) -> io::Result<Option<Self>> {
        if root.file_name() != Some(OsStr::new(name)) {
            return Ok(None);
        }
        let repository = Repository::open(root)?;
        let origin = repository.main;
        let records = worktree_list(&origin)?;
        let branch = format!("branch refs/heads/worktree-{name}");
        if !registration(&records, root)
            .is_some_and(|mut fields| fields.any(|field| field == branch.as_bytes()))
        {
            return Err(io::Error::other(
                "Unexpected branch for the background worktree.",
            ));
        }
        let base = revision(root, "HEAD")?
            .ok_or_else(|| io::Error::other("Missing background worktree HEAD."))?;
        Ok(Some(Self {
            root: root.to_owned(),
            binding: RecordedBinding::Git {
                base,
                repository: git_directory_identity(&origin)?,
                checkout: Some(checkout_identity(root)?),
            },
            origin,
        }))
    }

    pub(crate) fn check_background_removal(&self, id: &str) -> io::Result<bool> {
        let RecordedBinding::Git {
            base,
            repository,
            checkout: Some(checkout),
        } = &self.binding
        else {
            return Err(io::Error::other(
                "This worktree has no verified background owner.",
            ));
        };
        let name = format!("background-{id}");
        if self.root != self.origin.join(".claude/worktrees").join(&name)
            || git_directory_identity(&self.origin)? != *repository
        {
            return Err(io::Error::other(
                "The background worktree no longer belongs to its original repository.",
            ));
        }
        let records = worktree_list(&self.origin)?;
        if !directory(&self.root)? && registration(&records, &self.root).is_none() {
            return Ok(false);
        }
        if verify_location(&self.root)?.as_ref() != Some(&self.root)
            || checkout_identity(&self.root)? != *checkout
        {
            return Err(io::Error::other(
                "The background worktree has been replaced.",
            ));
        }
        let expected = format!("branch refs/heads/worktree-{name}");
        if !registration(&records, &self.root)
            .is_some_and(|mut fields| fields.any(|field| field == expected.as_bytes()))
            || revision(&self.root, "HEAD")?.as_ref() != Some(base)
        {
            return Err(io::Error::other(
                "The background worktree has commits or a branch change. Its files were kept.",
            ));
        }
        let mut status = git(&self.root);
        neutralize_checkout_filters(&self.root, &mut status)?;
        let changes = success(
            status
                .args([
                    "status",
                    "--porcelain",
                    "-z",
                    "--untracked-files=all",
                    "--ignored=matching",
                    "--ignore-submodules=none",
                ])
                .output()?,
        )?;
        if !changes.is_empty() {
            return Err(io::Error::other(
                "The background worktree has local files or changes. Its files were kept.",
            ));
        }
        Ok(true)
    }

    pub(crate) fn remove_background(&self, id: &str) -> io::Result<()> {
        if self.check_background_removal(id)? {
            let mut command = git(&self.origin);
            neutralize_checkout_filters(&self.root, &mut command)?;
            success(
                command
                    .args(["worktree", "remove", "--"])
                    .arg(&self.root)
                    .output()?,
            )?;
        }
        Ok(())
    }
}
