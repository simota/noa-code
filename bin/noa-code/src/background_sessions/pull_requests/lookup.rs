use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{Output, Stdio};

use futures_util::{StreamExt, stream};
use noa_code_tools::PermissionRules;
use serde_json::Value;
use tokio::process::Command;

use super::super::links::Request;
use super::records::{path, save_requests, saved_requests};
use super::status::Status;
use super::{Forge, LOOKUP_TIMEOUT, Programs, STATUS_FIELDS, Snapshot, Target};
use crate::{settings, worktree};

pub(super) async fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::from(worktree::git(cwd));
    command.args(args).stderr(Stdio::null());
    let output = run(command).await.ok()?;
    if !output.status.success() {
        return None;
    }
    let value = std::str::from_utf8(&output.stdout).ok()?.trim();
    (!value.is_empty() && !value.contains('\n')).then(|| value.to_owned())
}

pub(super) async fn lookup(
    programs: Programs<'_>,
    cwd: &Path,
    target: &Target,
    rules: &PermissionRules,
) -> Option<Snapshot> {
    let (forge, reference, repository) = match target {
        Target::GitHubBranch(reference) => (Forge::GitHub, Some(reference.clone()), None),
        Target::Checkout {
            forge,
            reference,
            repository,
        } => (*forge, reference.clone(), repository.clone()),
        Target::Known(request) if request.is_merge_request() => (
            Forge::GitLab,
            Some(request.number().to_string()),
            Some(request.project_url()),
        ),
        Target::Known(request) => (Forge::GitHub, Some(request.url()), None),
    };
    let reference = reference.as_deref();
    let repository = repository.as_deref();
    let output = match forge {
        Forge::GitHub => github_view(programs.github, cwd, reference, repository, rules).await?,
        Forge::GitLab => {
            view(
                forge,
                programs.gitlab,
                cwd,
                view_args(
                    vec!["mr", "view", "--output", "json"],
                    reference,
                    repository,
                ),
                rules,
            )
            .await?
        }
    };
    if !output.status.success() {
        return None;
    }
    let result: Value = serde_json::from_slice(&output.stdout).ok()?;
    let (url, status, open) = match forge {
        Forge::GitHub => (
            &result["url"],
            Status::from_github(&result),
            result["state"] == "OPEN",
        ),
        Forge::GitLab => (
            &result["web_url"],
            Status::from_gitlab(&result),
            result["state"] == "opened",
        ),
    };
    let request = Request::parse(url.as_str()?)?;
    if request.is_merge_request() != (forge == Forge::GitLab)
        || matches!(target, Target::Known(expected) if *expected != request)
    {
        return None;
    }
    Some(Snapshot {
        request,
        status,
        open,
    })
}

async fn github_view(
    gh: &OsStr,
    cwd: &Path,
    reference: Option<&str>,
    repository: Option<&str>,
    rules: &PermissionRules,
) -> Option<Output> {
    let args = |fields| view_args(vec!["pr", "view", "--json", fields], reference, repository);
    let output = view(Forge::GitHub, gh, cwd, args(STATUS_FIELDS), rules).await?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        if STATUS_FIELDS
            .split(',')
            .skip(2)
            .any(|field| error.contains(field))
        {
            return view(Forge::GitHub, gh, cwd, args("url,state"), rules).await;
        }
    }
    Some(output)
}

pub(super) fn view_args<'a>(
    mut args: Vec<&'a str>,
    reference: Option<&'a str>,
    repository: Option<&'a str>,
) -> Vec<&'a str> {
    if let Some(repository) = repository {
        args.extend(["--repo", repository]);
    }
    if let Some(reference) = reference {
        args.extend(["--", reference]);
    }
    args
}

async fn view(
    forge: Forge,
    executable: &OsStr,
    cwd: &Path,
    args: Vec<&str>,
    rules: &PermissionRules,
) -> Option<Output> {
    run(view_command(forge, executable, cwd, args, rules)?)
        .await
        .ok()
}

pub(super) fn view_command(
    forge: Forge,
    executable: &OsStr,
    cwd: &Path,
    args: Vec<&str>,
    rules: &PermissionRules,
) -> Option<Command> {
    if !view_allowed(forge, &args, rules) {
        return None;
    }
    let mut command = Command::new(executable);
    command.current_dir(cwd).args(args);
    match forge {
        Forge::GitHub => command
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1"),
        Forge::GitLab => command
            .env("GLAB_CHECK_UPDATE", "false")
            .env("GLAB_SEND_TELEMETRY", "false"),
    };
    Some(command)
}

pub(super) fn view_allowed(forge: Forge, args: &[&str], rules: &PermissionRules) -> bool {
    let spelling = std::iter::once(forge.program().to_owned())
        .chain(
            args.iter()
                .map(|arg| format!("'{}'", arg.replace('\'', "'\\''"))),
        )
        .collect::<Vec<_>>()
        .join(" ");
    rules.permits_automatic_network_command(&spelling)
}

pub(super) async fn refresh(
    job: &Path,
    cwd: &Path,
    programs: Programs<'_>,
    rules: &PermissionRules,
) -> io::Result<()> {
    let record = settings::read_object(&path(job), job)?;
    let requests = saved_requests(&record);
    let updated = stream::iter(
        requests
            .into_iter()
            .filter(|(_, status)| *status != Status::Merged),
    )
    .map(|(request, _)| async move {
        let snapshot = lookup(programs, cwd, &Target::Known(request), rules).await?;
        Some((snapshot.request, snapshot.status))
    })
    .buffer_unordered(4)
    .filter_map(std::future::ready)
    .collect()
    .await;
    save_requests(job, updated)
}

pub(super) async fn run(mut command: Command) -> io::Result<Output> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    tokio::time::timeout(LOOKUP_TIMEOUT, command.output())
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
}
