use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use noa_code_tools::PermissionRules;
use tokio::io::AsyncReadExt;

use super::ORIGIN_HEAD;
use super::command::git;
use super::filters::{checkout_filter_query, configure_checkout_filters};

#[derive(Default)]
pub(crate) struct WorktreeStatus {
    pub(crate) staged: bool,
    pub(crate) modified: bool,
    pub(crate) untracked: bool,
}

pub(crate) const WORKTREE_STATUS_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) async fn git_review_directory(
    directory: &Path,
    allowed_directory: &Path,
    rules: &PermissionRules,
) -> Option<(PathBuf, PathBuf)> {
    let cwd = tokio::fs::canonicalize(directory).await.ok()?;
    if directory != allowed_directory
        && (!cwd.starts_with(tokio::fs::canonicalize(allowed_directory).await.ok()?)
            || rules
                .change_directory_target(allowed_directory, directory)
                .ok()?
                != cwd)
    {
        return None;
    }
    let location = tokio::process::Command::from(git(&cwd))
        .args(["rev-parse", "--show-toplevel"])
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if !location.status.success() {
        return None;
    }
    let root = Path::new(OsStr::from_bytes(location.stdout.strip_suffix(b"\n")?));
    (root.is_absolute() && cwd.starts_with(root)).then(|| (cwd, root.to_owned()))
}

pub(crate) async fn worktree_status(
    directory: &Path,
    allowed_directory: &Path,
    rules: &PermissionRules,
) -> Option<(PathBuf, PathBuf, WorktreeStatus)> {
    tokio::time::timeout(WORKTREE_STATUS_TIMEOUT, async {
        let (cwd, root) = git_review_directory(directory, allowed_directory, rules).await?;
        let output = git_status_rows(&cwd, &root).await?;
        Some((cwd, root, summarize_worktree_status(&output)?))
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn git_status_snapshot(
    directory: &Path,
    rules: &PermissionRules,
) -> Option<String> {
    const MAX_STATUS_CONTEXT_BYTES: usize = 16 * 1024;
    if !rules.permits_tool("read") || rules.has_read_restrictions() {
        return None;
    }
    tokio::time::timeout(WORKTREE_STATUS_TIMEOUT, async {
        let (cwd, root) = git_review_directory(directory, directory, rules).await?;
        let (rows, branch, remote, commits) = tokio::join!(
            git_status_rows(&cwd, &root),
            snapshot_git_text(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"]),
            snapshot_git_text(&root, &["symbolic-ref", "--quiet", ORIGIN_HEAD]),
            snapshot_git_text(
                &root,
                &[
                    "log",
                    "-5",
                    "--no-show-signature",
                    "--format=%h %s",
                    "HEAD",
                    "--"
                ]
            ),
        );
        let rows = rows?;
        let mut main = remote
            .as_deref()
            .and_then(|name| name.strip_prefix("refs/remotes/origin/"));
        if main.is_none() {
            for candidate in ["main", "master"] {
                let reference = format!("refs/heads/{candidate}");
                if snapshot_git_text(&root, &["show-ref", "--verify", "--quiet", &reference])
                    .await
                    .is_some()
                {
                    main = Some(candidate);
                    break;
                }
            }
        }
        if rules.has_read_restrictions() || !rules.permits_tool("read") {
            return None;
        }
        let branch = branch.as_deref().unwrap_or("detached HEAD").escape_debug();
        let mut snapshot = format!("Current branch {branch}\n");
        if let Some(main) = main {
            snapshot.push_str(&format!("Main branch {}\n", main.escape_debug()));
        }
        snapshot.push_str("\nWorking tree\n");
        if rows.is_empty() {
            snapshot.push_str("Clean.\n");
        }
        for row in rows.split(|&byte| byte == 0).filter(|row| !row.is_empty()) {
            let row = String::from_utf8_lossy(row).escape_debug().to_string();
            if snapshot.len() + row.len() + 1 > MAX_STATUS_CONTEXT_BYTES {
                snapshot.push_str("[Additional status entries omitted.]\n");
                break;
            }
            snapshot.push_str(&row);
            snapshot.push('\n');
        }
        if let Some(commits) = commits.filter(|commits| !commits.is_empty()) {
            snapshot.push_str("\nRecent commits\n");
            for commit in commits.lines() {
                snapshot.push_str(&commit.escape_debug().to_string());
                snapshot.push('\n');
            }
        }
        Some(snapshot)
    })
    .await
    .ok()
    .flatten()
}

async fn snapshot_git_text(root: &Path, args: &[&str]) -> Option<String> {
    let mut command = git(root);
    command.args(args);
    let output = bounded_git_stdout(command, 8 * 1024).await?;
    Some(String::from_utf8_lossy(&output).trim_end().to_owned())
}

async fn git_status_rows(cwd: &Path, root: &Path) -> Option<Vec<u8>> {
    const MAX_STATUS_BYTES: u64 = 4 * 1024 * 1024;
    let filters = tokio::process::Command::from(checkout_filter_query(cwd))
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    let mut command = git(cwd);
    configure_checkout_filters(filters, &mut command).ok()?;
    command.arg("--work-tree").arg(root);
    command.args([
        "-c",
        "status.submoduleSummary=false",
        "status",
        "--porcelain=v1",
        "-z",
        "--no-renames",
        "--untracked-files=normal",
        "--ignore-submodules=dirty",
    ]);
    bounded_git_stdout(command, MAX_STATUS_BYTES).await
}

async fn bounded_git_stdout(mut command: Command, limit: u64) -> Option<Vec<u8>> {
    command.stderr(Stdio::null()).stdout(Stdio::piped());
    let mut child = tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut output = Vec::new();
    child
        .stdout
        .take()?
        .take(limit + 1)
        .read_to_end(&mut output)
        .await
        .ok()?;
    (output.len() as u64 <= limit && child.wait().await.ok()?.success()).then_some(output)
}

fn summarize_worktree_status(output: &[u8]) -> Option<WorktreeStatus> {
    let mut status = WorktreeStatus::default();
    let rows = output.strip_suffix(b"\0").unwrap_or(output);
    for row in rows.split(|byte| *byte == 0).filter(|row| !row.is_empty()) {
        let [index, worktree, b' ', ..] = row else {
            return None;
        };
        if (*index, *worktree) == (b'?', b'?') {
            status.untracked = true;
        } else {
            status.staged |= *index != b' ';
            status.modified |= *worktree != b' ';
        }
    }
    Some(status)
}
