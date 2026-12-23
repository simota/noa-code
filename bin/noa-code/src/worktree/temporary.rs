use std::io;
use std::path::{Path, PathBuf};

use super::command::{git, success};
use super::filters::neutralize_checkout_filters;
use super::identity::{checkout_identity, git_directory_identity};
use super::inventory::{registration, worktree_list};
use super::recorded::{RecordedBinding, RecordedCheckout};
use super::repository::Repository;

pub struct Temporary {
    pub path: PathBuf,
    pub(super) main: PathBuf,
    pub(super) reference: String,
    pub(super) base: String,
    pub(super) lock: String,
}

impl Temporary {
    pub fn record(&self, origin: &Path) -> io::Result<RecordedCheckout> {
        Ok(RecordedCheckout {
            origin: origin.to_owned(),
            root: self.path.clone(),
            binding: RecordedBinding::Git {
                base: self.base.clone(),
                repository: git_directory_identity(&self.main)?,
                checkout: Some(checkout_identity(&self.path)?),
            },
        })
    }

    pub fn finish(self, completed: bool) -> io::Result<Cleanup> {
        if self.path.canonicalize()? != self.path {
            return Ok(Cleanup::Kept);
        }
        let repository = Repository::open(&self.path)?;
        if repository.checkout != self.path || repository.main != self.main {
            return Ok(Cleanup::Kept);
        }
        let expected_lock = format!("locked {}", self.lock);
        let owns_lock = |row: &[u8]| row == expected_lock.as_bytes();
        let records = worktree_list(&self.main)?;
        let fields: Vec<_> = registration(&records, &self.path)
            .into_iter()
            .flatten()
            .collect();
        if !fields.iter().copied().any(owns_lock) {
            return Ok(Cleanup::Kept);
        }
        let expected_head = format!("HEAD {}", self.base);
        let expected_branch = format!("branch {}", self.reference);
        let inspect = completed
            && fields.contains(&expected_head.as_bytes())
            && fields.contains(&expected_branch.as_bytes());
        let clean = if inspect { self.is_clean() } else { Ok(false) };
        let records = worktree_list(&self.main)?;
        if !registration(&records, &self.path).is_some_and(|mut fields| fields.any(owns_lock)) {
            return Ok(Cleanup::Kept);
        }
        success(
            git(&self.main)
                .args(["worktree", "unlock", "--"])
                .arg(&self.path)
                .output()?,
        )?;
        if !clean?
            || !registration(&records, &self.path).is_some_and(|fields| {
                let fields: Vec<_> = fields.collect();
                fields.contains(&expected_head.as_bytes())
                    && fields.contains(&expected_branch.as_bytes())
            })
        {
            return Ok(Cleanup::Kept);
        }
        let mut remove = git(&self.main);
        neutralize_checkout_filters(&self.path, &mut remove)?;
        success(
            remove
                .args(["worktree", "remove", "--"])
                .arg(&self.path)
                .output()?,
        )?;
        let branch_kept = match worktree_list(&self.main) {
            Ok(list)
                if !list
                    .split(|byte| *byte == 0)
                    .any(|row| row == expected_branch.as_bytes()) =>
            {
                !git(&self.main)
                    .args(["update-ref", "-d", &self.reference, &self.base])
                    .output()
                    .is_ok_and(|result| result.status.success())
            }
            _ => true,
        };
        Ok(if branch_kept {
            Cleanup::BranchKept(self.reference)
        } else {
            Cleanup::Removed
        })
    }

    fn is_clean(&self) -> io::Result<bool> {
        for reference in ["HEAD", self.reference.as_str()] {
            let history = success(
                git(&self.path)
                    .args(["reflog", "show", "--format=%H", reference])
                    .output()?,
            )?;
            if history.is_empty()
                || history
                    .split(|byte| *byte == b'\n')
                    .any(|row| !row.is_empty() && row != self.base.as_bytes())
            {
                return Ok(false);
            }
        }
        let tracked = success(
            git(&self.path)
                .args(["ls-files", "-v", "--stage", "-z"])
                .output()?,
        )?;
        if tracked
            .split(|byte| *byte == 0)
            .filter(|row| !row.is_empty())
            .any(|row| !row.starts_with(b"H ") || row.starts_with(b"H 160000 "))
        {
            return Ok(false);
        }
        let mut status = git(&self.path);
        neutralize_checkout_filters(&self.path, &mut status)?;
        let changes = success(
            status
                .args([
                    "-c",
                    "core.ignoreStat=false",
                    "-c",
                    "core.filemode=true",
                    "status",
                    "--porcelain",
                    "--untracked-files=all",
                    "--ignored",
                    "-z",
                ])
                .output()?,
        )?;
        Ok(changes.is_empty())
    }
}

pub enum Cleanup {
    Kept,
    Removed,
    BranchKept(String),
}
