use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

use super::SUBAGENT_LOCK;
use super::command::{git, success};
use super::identity::{
    checkout_identity, git_directory_identity, metadata_identity, same_directory,
};
use super::inventory::{directory, registration, revision, worktree_list};
use super::recorded::{RecordedBinding, RecordedCheckout};
use super::repository::Repository;
use super::subagent::{HookCheckout, SubagentCheckout};
use super::temporary::Temporary;
use crate::managed_sessions::{parse_session_id, random_session_id};
use noa_code_core::file_lock::FileLock;

impl RecordedCheckout {
    pub fn acquire(&mut self, cwd: &Path) -> io::Result<SubagentCheckout> {
        let RecordedBinding::Git {
            base,
            repository: saved_repository,
            checkout,
        } = &mut self.binding
        else {
            if self.origin != cwd
                && !Repository::open(cwd).is_ok_and(|repository| repository.checkout == self.origin)
            {
                return Err(io::Error::other(
                    "the hook-created worktree belongs to a different workspace",
                ));
            }
            return self.acquire_hook();
        };
        let repository = Repository::open(cwd)?;
        let name = self
            .root
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|name| {
                name.strip_prefix("agent-").is_some_and(|id| {
                    parse_session_id(id)
                        .as_ref()
                        .is_ok_and(|parsed| parsed == id)
                })
            })
            .ok_or_else(|| io::Error::other("invalid saved subagent worktree name"))?;
        if self.origin != repository.checkout
            || self.root != repository.destination(name)?
            || *saved_repository != git_directory_identity(&repository.main)?
        {
            return Err(io::Error::other(
                "the worktree belongs to a different Git repository",
            ));
        }
        let lock = format!(
            "{SUBAGENT_LOCK}{} {}",
            std::process::id(),
            random_session_id()?
        );
        let reference = format!("refs/heads/worktree-{name}");
        if let Some(expected) = checkout.as_ref() {
            let matches = || {
                Ok::<_, io::Error>(
                    directory(&self.root)?
                        && self.root.canonicalize()? == self.root
                        && repository.checkout_for(&self.root)?
                        && checkout_identity(&self.root)? == *expected,
                )
            };
            if !matches()? {
                return Err(io::Error::other(
                    "the original subagent worktree is missing or has been replaced",
                ));
            }
            success(
                git(&repository.main)
                    .args(["worktree", "lock", "--reason", &lock, "--"])
                    .arg(&self.root)
                    .output()?,
            )?;
            if !matches().unwrap_or(false) {
                unlock_owned(&repository.main, &self.root, &lock)?;
                return Err(io::Error::other(
                    "the original subagent worktree changed while locking it",
                ));
            }
        } else {
            if directory(&self.root)? || repository.registered.contains(&self.root) {
                return Err(io::Error::other(
                    "the removed subagent worktree's path is now in use",
                ));
            }
            if revision(&repository.checkout, base)?.as_deref() != Some(base) {
                return Err(io::Error::other(
                    "the original worktree base commit is no longer available",
                ));
            }
            repository.create_at(name, &self.root, base, Some(&lock), |_, _, _| false)?;
            match checkout_identity(&self.root) {
                Ok(identity) => *checkout = Some(identity),
                Err(error) => {
                    unlock_owned(&repository.main, &self.root, &lock)?;
                    return Err(error);
                }
            }
        }
        Ok(SubagentCheckout::Git(Temporary {
            path: self.root.clone(),
            main: repository.main,
            reference,
            base: base.clone(),
            lock,
        }))
    }

    pub(super) fn acquire_hook(&self) -> io::Result<SubagentCheckout> {
        let RecordedBinding::Hook {
            origin_identity,
            root_identity,
        } = &self.binding
        else {
            unreachable!("expected hook-created worktree");
        };
        let replaced = || {
            io::Error::other("the original hook-created worktree is missing or has been replaced")
        };
        if !same_directory(&self.origin, origin_identity)
            || !same_directory(&self.root, root_identity)
        {
            return Err(replaced());
        }
        let directory = FileLock::try_exclusive(fs::File::open(&self.root)?)?;
        if metadata_identity(&directory.metadata()?)? != *root_identity
            || !same_directory(&self.root, root_identity)
        {
            return Err(replaced());
        }
        Ok(SubagentCheckout::Hook(HookCheckout {
            recorded: self.clone(),
            _directory: directory,
        }))
    }
}

pub(super) fn unlock_owned(main: &Path, path: &Path, lock: &str) -> io::Result<()> {
    let records = worktree_list(main)?;
    let expected = format!("locked {lock}");
    if registration(&records, path)
        .is_some_and(|mut fields| fields.any(|field| field == expected.as_bytes()))
    {
        success(
            git(main)
                .args(["worktree", "unlock", "--"])
                .arg(path)
                .output()?,
        )?;
    }
    Ok(())
}
