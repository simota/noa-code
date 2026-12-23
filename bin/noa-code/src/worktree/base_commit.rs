use std::fs;
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::ORIGIN_HEAD;
use super::change_request::request_git_output;
use super::command::{git, success};
use super::identity::git_directory;
use super::inventory::revision;
use super::repository::Repository;

const FRESH_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

const FRESH_FETCH_AGE: Duration = Duration::from_secs(24 * 60 * 60);

impl Repository {
    pub(crate) async fn base_commit(&self, use_head: bool) -> io::Result<String> {
        if !use_head {
            let cached = revision(&self.checkout, ORIGIN_HEAD)?;
            if cached.is_none() || !self.recent_fetch() {
                let _ = tokio::time::timeout(FRESH_FETCH_TIMEOUT, self.refresh_origin_head()).await;
            }
            if let Some(base) = revision(&self.checkout, ORIGIN_HEAD)? {
                return Ok(base);
            }
        }
        revision(&self.checkout, "HEAD")?.ok_or_else(|| {
            io::Error::other("the repository needs a commit before starting a worktree")
        })
    }

    fn recent_fetch(&self) -> bool {
        let now = SystemTime::now();
        let Ok(git) = git_directory(&self.main) else {
            return false;
        };
        let recent = |directory: &Path| {
            fs::symlink_metadata(directory.join("FETCH_HEAD"))
                .ok()
                .filter(|entry| entry.is_file() && entry.len() != 0)
                .and_then(|entry| entry.modified().ok())
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age < FRESH_FETCH_AGE)
        };
        recent(&git)
            || fs::read_dir(git.join("worktrees")).is_ok_and(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    entry.file_type().is_ok_and(|kind| kind.is_dir()) && recent(&entry.path())
                })
            })
    }

    async fn refresh_origin_head(&self) -> io::Result<()> {
        let heads =
            request_git_output(&self.main, &["ls-remote", "--symref", "origin", "HEAD"]).await?;
        let heads = std::str::from_utf8(&heads).map_err(io::Error::other)?;
        let branch = heads
            .lines()
            .find_map(|line| {
                line.strip_prefix("ref: refs/heads/")?
                    .strip_suffix("\tHEAD")
            })
            .filter(|branch| *branch != "HEAD")
            .ok_or_else(|| io::Error::other("origin has no default branch"))?;
        let source = format!("refs/heads/{branch}");
        success(
            git(&self.main)
                .args(["check-ref-format", &source])
                .output()?,
        )?;
        let tracking = format!("refs/remotes/origin/{branch}");
        request_git_output(
            &self.main,
            &[
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-auto-maintenance",
                "--refmap=",
                "origin",
                &format!("+{source}:{tracking}"),
            ],
        )
        .await?;
        success(
            git(&self.main)
                .args(["symbolic-ref", ORIGIN_HEAD, &tracking])
                .output()?,
        )?;
        Ok(())
    }
}
