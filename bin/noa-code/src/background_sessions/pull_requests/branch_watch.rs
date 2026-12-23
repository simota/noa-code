use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use noa_code_tools::hooks::shell_calls;
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use super::super::links::Request;
use super::current_branch::CurrentBranch;
use super::lookup::git_output;
use super::{BRANCH_CHECK_INTERVAL, Forge, REFRESH_INTERVAL};

pub(super) fn branch_status_fields(
    forge: Forge,
    host: &str,
    head: &str,
    result: &Value,
) -> Option<Value> {
    let (url, review) = match forge {
        Forge::GitHub if result["state"] == "OPEN" && result["headRefName"] == head => (
            result["url"].as_str()?,
            if result["isDraft"] == true {
                Some("draft")
            } else {
                match result["reviewDecision"].as_str() {
                    Some("APPROVED") => Some("approved"),
                    Some("REVIEW_REQUIRED" | "") | None => Some("pending"),
                    Some("CHANGES_REQUESTED") => Some("changes_requested"),
                    _ => None,
                }
            },
        ),
        Forge::GitLab if result["state"] == "opened" && result["source_branch"] == head => (
            result["web_url"].as_str()?,
            Some(
                if result["draft"] == true
                    || result["work_in_progress"] == true
                    || result["detailed_merge_status"] == "draft_status"
                {
                    "draft"
                } else if result["detailed_merge_status"] == "mergeable" {
                    "approved"
                } else {
                    "pending"
                },
            ),
        ),
        _ => return None,
    };
    if reqwest::Url::parse(url).ok()?.host_str()? != host {
        return None;
    }
    let request = Request::parse_on_host(url, host)?;
    if request.is_merge_request() != (forge == Forge::GitLab) {
        return None;
    }
    let mut value = json!({"number":request.number(),"url":request.url()});
    if let Some(review) = review {
        value["review_state"] = json!(review);
    }
    if request.is_merge_request() {
        value["kind"] = json!("mr");
    }
    Some(value)
}

pub(crate) struct BranchWatch {
    cwd: PathBuf,
    result: watch::Receiver<Option<BranchIndicator>>,
    task: JoinHandle<()>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum BranchIndicator {
    Request(BranchStatus),
    InstallGh,
    LoginToGitHub,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct BranchStatus {
    pub(super) branch: String,
    pub(super) fields: Value,
    pub(super) source_url: String,
}

impl BranchStatus {
    pub(crate) fn fields(&self) -> &Value {
        &self.fields
    }

    pub(crate) fn display_url(&self, template: Option<&str>) -> Option<String> {
        let url = self.fields["url"].as_str()?;
        Some(
            template
                .filter(|_| self.fields["kind"] != "mr")
                .and_then(|template| super::super::links::expand_pr_url(&self.source_url, template))
                .unwrap_or_else(|| url.to_owned()),
        )
    }

    pub(crate) async fn for_directory(self, cwd: &Path) -> Option<Value> {
        let head = git_output(cwd, &["symbolic-ref", "--quiet", "HEAD"]).await?;
        (head.strip_prefix("refs/heads/")? == self.branch).then_some(self.fields)
    }
}

impl BranchWatch {
    pub(crate) fn start(
        cwd: PathBuf,
        permissions: crate::permission_controls::Controls,
        refresh: Arc<Notify>,
    ) -> Self {
        let (send, result) = watch::channel(None);
        let task = tokio::spawn(watch_branch(cwd.clone(), permissions, refresh, send));
        Self { cwd, result, task }
    }

    pub(crate) fn in_directory(&self, cwd: &Path) -> bool {
        self.cwd == cwd
    }

    pub(crate) fn value(&self) -> Option<BranchIndicator> {
        self.result.borrow().clone()
    }
}

impl Drop for BranchWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn watch_branch(
    cwd: PathBuf,
    permissions: crate::permission_controls::Controls,
    refresh: Arc<Notify>,
    send: watch::Sender<Option<BranchIndicator>>,
) {
    let rules = permissions.rules();
    let mut previous = None;
    let mut next_lookup = Instant::now();
    loop {
        let target = if rules.can_use_shell() && !rules.planning() {
            CurrentBranch::read(&cwd).await.and_then(|branch| {
                let forges = branch.allowed_forges(rules);
                (!forges.is_empty()).then_some((branch, forges))
            })
        } else {
            None
        };
        if target != previous {
            send.send_replace(None);
            next_lookup = Instant::now();
        }
        if let Some((branch, forges)) = &target
            && Instant::now() >= next_lookup
        {
            let result = branch.lookup(&cwd, rules, forges).await;
            if branch.allowed_forges(rules) != *forges
                || CurrentBranch::read(&cwd).await.as_ref() != Some(branch)
            {
                send.send_replace(None);
                previous = None;
                continue;
            }
            send.send_replace(result);
            next_lookup = Instant::now() + REFRESH_INTERVAL;
        }
        previous = target;
        tokio::select! {
            _ = tokio::time::sleep(BRANCH_CHECK_INTERVAL) => {}
            _ = refresh.notified() => next_lookup = Instant::now(),
        }
    }
}

pub(crate) fn changes_branch_status(command: &str) -> bool {
    let (calls, complete) = shell_calls(command);
    complete && calls.iter().any(|args| match args.as_slice() {
        [program, rest @ ..] if program == "git" => {
            let mut rest = rest;
            while let [flag, _, tail @ ..] = rest && flag == "-C" {
                rest = tail;
            }
            matches!(rest, [action, ..] if matches!(action.as_str(), "push" | "switch" | "checkout"))
        }
        [program, group, action, ..] => matches!(
            (program.as_str(), group.as_str(), action.as_str()),
            ("gh", "pr", "create" | "close" | "reopen" | "checkout" | "edit" | "merge" | "ready" | "review")
                | ("gh", "auth", "login" | "logout" | "switch" | "refresh")
                | ("glab", "mr", "create" | "close" | "reopen" | "checkout" | "update" | "merge" | "approve" | "revoke")
        ),
        _ => false,
    })
}
