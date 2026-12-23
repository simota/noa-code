use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use super::command::{git, remote_host_and_path, success};
use crate::background_sessions::links;
use crate::managed_sessions::random_session_id;

const REQUEST_FETCH_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) struct ChangeRequest {
    pub(super) number: u64,
    pub(super) merge_request: Option<bool>,
}

impl ChangeRequest {
    pub(super) fn parse(argument: &str) -> io::Result<Option<Self>> {
        let invalid = || {
            io::Error::other(
                "expected #<number> or a GitHub pull request or GitLab merge request URL",
            )
        };
        if let Some(number) = argument.strip_prefix('#') {
            return links::number_value(number)
                .map(|number| {
                    Some(Self {
                        number,
                        merge_request: None,
                    })
                })
                .ok_or_else(invalid);
        }
        if argument.contains("://") {
            let request = links::Request::parse_worktree_url(argument).ok_or_else(invalid)?;
            return Ok(Some(Self {
                number: request.number(),
                merge_request: Some(request.is_merge_request()),
            }));
        }
        Ok(None)
    }

    async fn remote_ref(&self, cwd: &Path) -> io::Result<String> {
        let origin = git(cwd).args(["remote", "get-url", "origin"]).output()?;
        if !origin.status.success() {
            return Err(io::Error::other("no origin remote is configured"));
        }
        let origin = String::from_utf8_lossy(&origin.stdout);
        let host = remote_host_and_path(origin.trim()).map(|(host, _)| host);
        let pull = format!("refs/pull/{}/head", self.number);
        let merge = format!("refs/merge-requests/{}/head", self.number);
        match host.as_deref() {
            Some("github.com") => return Ok(pull),
            Some("gitlab.com") => return Ok(merge),
            _ => {}
        }
        if let Some(merge_request) = self.merge_request {
            return Ok(if merge_request { merge } else { pull });
        }
        let output =
            request_git_output(cwd, &["ls-remote", "--refs", "origin", &pull, &merge]).await?;
        let output = std::str::from_utf8(&output).map_err(io::Error::other)?;
        let mut heads = output.lines().filter_map(|line| line.split_once('\t'));
        let pull_head = heads
            .clone()
            .find_map(|(oid, name)| (name == pull).then_some(oid));
        let merge_head = heads.find_map(|(oid, name)| (name == merge).then_some(oid));
        match (pull_head, merge_head) {
            (Some(left), Some(right)) if left != right => Err(io::Error::other(format!(
                "Cannot use PR/MR #{}: origin has both refs at different commits; pass a GitHub PR or GitLab MR URL",
                self.number
            ))),
            (Some(_), _) => Ok(pull),
            (_, Some(_)) => Ok(merge),
            _ => Err(io::Error::other("origin has no matching PR or MR head")),
        }
    }

    pub(super) async fn fetch<'a>(&self, cwd: &'a Path) -> io::Result<FetchedChange<'a>> {
        let source = self.remote_ref(cwd).await?;
        let destination = FetchedChange {
            cwd,
            reference: format!("refs/noa-code/worktree-fetch/{}", random_session_id()?),
        };
        request_git_output(
            cwd,
            &[
                "fetch",
                "--no-write-fetch-head",
                "--no-tags",
                "--no-recurse-submodules",
                "--refmap=",
                "origin",
                &format!("{source}:{}", destination.reference),
            ],
        )
        .await?;
        Ok(destination)
    }
}

pub(super) struct FetchedChange<'a> {
    cwd: &'a Path,
    pub(super) reference: String,
}

impl Drop for FetchedChange<'_> {
    fn drop(&mut self) {
        let _ = git(self.cwd)
            .args(["update-ref", "-d", &self.reference])
            .output();
    }
}

pub(super) async fn request_git_output(cwd: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
    let mut command = git(cwd);
    command.args([
        "-c",
        "protocol.https.allow=always",
        "-c",
        "protocol.http.allow=always",
        "-c",
        "protocol.ssh.allow=always",
        "-c",
        "protocol.git.allow=always",
        "-c",
        "protocol.file.allow=always",
        "-c",
        "credential.interactive=false",
    ]);
    command
        .env(
            "GIT_SSH_COMMAND",
            "ssh -oBatchMode=yes -oStrictHostKeyChecking=yes",
        )
        .env("GIT_ASKPASS", "/bin/false")
        .stderr(Stdio::null())
        .args(args);
    let output = tokio::time::timeout(
        REQUEST_FETCH_TIMEOUT,
        tokio::process::Command::from(command)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request to origin timed out"))??;
    success(output)
}
