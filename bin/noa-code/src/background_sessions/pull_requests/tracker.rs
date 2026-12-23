use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use futures_util::{StreamExt, stream};
use noa_code_tools::PermissionRules;
use noa_code_tools::hooks::{ShellStatement, literal_command, shell_and_lists};

use super::super::links::{Request, request_command, requests_in};
use super::lookup::{git_output, lookup};
use super::records::save_requests;
use super::status::Status;
use super::{Event, Forge, PUSH_RETRIES, Programs, Requests, Target};

#[derive(Default)]
pub(crate) struct Tracker {
    pending: BTreeMap<PathBuf, BTreeMap<Target, u8>>,
}

impl Tracker {
    pub(super) async fn observe(
        &mut self,
        job: &Path,
        directory: PathBuf,
        event: Event,
        programs: Programs<'_>,
        rules: &PermissionRules,
    ) -> io::Result<()> {
        let mut targets = self.pending.get(&directory).cloned().unwrap_or_default();
        for remaining in targets.values_mut() {
            *remaining -= 1;
        }
        let mut links = Requests::new();
        match event {
            Event::Checkout(target) => {
                targets.entry(target).or_insert(0);
            }
            Event::Push(refspecs) => {
                for reference in push_branches(&directory, &refspecs).await {
                    targets.insert(Target::GitHubBranch(reference), PUSH_RETRIES);
                }
            }
            Event::Reported(requests) => {
                for request in requests {
                    targets.entry(Target::Known(request.clone())).or_insert(0);
                    links.insert(request, Status::Unknown);
                }
            }
            Event::FollowUp => (),
        }
        let mut lookups = stream::iter(targets)
            .map(|(target, retries)| {
                let directory = &directory;
                async move {
                    let snapshot = lookup(programs, directory, &target, rules).await;
                    (target, retries, snapshot)
                }
            })
            .buffer_unordered(4);
        let mut pending = BTreeMap::new();
        while let Some((target, retries, snapshot)) = lookups.next().await {
            match snapshot {
                Some(snapshot) if snapshot.open || links.contains_key(&snapshot.request) => {
                    links.insert(snapshot.request, snapshot.status);
                }
                _ if retries > 0 => {
                    pending.insert(target, retries);
                }
                _ => (),
            }
        }
        drop(lookups);
        save_requests(job, links)?;
        if pending.is_empty() {
            self.pending.remove(&directory);
        } else {
            self.pending.insert(directory, pending);
        }
        Ok(())
    }
}

pub(super) fn inspect(cwd: &Path, command: &str, output: &str) -> Option<(PathBuf, Event)> {
    let mut directory = cwd.to_owned();
    let words =
        literal_command(command).or_else(|| after_directory_changes(&mut directory, command))?;
    let (program, mut args) = words.split_first()?;
    let event = match program.as_str() {
        "git" => {
            while let [flag, path, rest @ ..] = args
                && flag == "-C"
            {
                directory.push(path);
                args = rest;
            }
            match args {
                [operation, options @ ..] if operation == "push" => push(options)?,
                [operation, ..] if !operation.starts_with('-') => Event::FollowUp,
                _ => return None,
            }
        }
        "gh" | "glab" => match args {
            [group, action, options @ ..]
                if program == "gh" && group == "pr" && action == "checkout" =>
            {
                Event::Checkout(checkout_target(Forge::GitHub, options)?)
            }
            [group, action, options @ ..]
                if program == "glab" && group == "mr" && action == "checkout" =>
            {
                Event::Checkout(checkout_target(Forge::GitLab, options)?)
            }
            _ if request_command(command) => Event::Reported(requests_in(output).collect()),
            _ => Event::FollowUp,
        },
        "curl" => Event::FollowUp,
        _ => return None,
    };
    Some((directory, event))
}

fn after_directory_changes(directory: &mut PathBuf, command: &str) -> Option<Vec<String>> {
    let [list]: [Vec<ShellStatement>; 1] = shell_and_lists(command)?.try_into().ok()?;
    let mut words = list
        .into_iter()
        .map(|statement| match statement {
            ShellStatement::Command {
                argv,
                substitutions,
                ..
            } if substitutions.is_empty()
                && !argv
                    .iter()
                    .any(|arg| arg.contains(['$', '*', '?', '~', '[', '{'])) =>
            {
                Some(argv)
            }
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let last = words.pop()?;
    for change in words {
        match &change[..] {
            [cd, path] if cd == "cd" && !path.starts_with('-') => directory.push(path),
            [cd, flag, path] if cd == "cd" && flag == "--" => directory.push(path),
            _ => return None,
        }
    }
    Some(last)
}

fn checkout_target(forge: Forge, args: &[String]) -> Option<Target> {
    let mut reference = None;
    let mut repository = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "-R" | "--repo" => repository = Some(args.next()?.to_owned()),
            "-b" | "--branch" => {
                args.next()?;
            }
            "-u" | "--set-upstream-to" | "--worktree" if forge == Forge::GitLab => {
                args.next()?;
            }
            "--force" | "-f" | "--detach" | "--recurse-submodules" | "--" => (),
            _ if arg.starts_with("--repo=") => repository = Some(arg[7..].to_owned()),
            _ if arg.starts_with("--branch=") => (),
            _ if forge == Forge::GitLab
                && (arg.starts_with("--set-upstream-to=") || arg.starts_with("--worktree=")) => {}
            _ if !arg.starts_with('-') && reference.is_none() => reference = Some(arg.to_owned()),
            _ => return None,
        }
    }
    if forge == Forge::GitHub && reference.is_none() {
        return None;
    }
    if forge == Forge::GitLab
        && repository.is_none()
        && let Some(request) = reference
            .as_deref()
            .and_then(Request::parse)
            .filter(Request::is_merge_request)
    {
        return Some(Target::Known(request));
    }
    Some(Target::Checkout {
        forge,
        reference,
        repository,
    })
}

pub(super) fn push(args: &[String]) -> Option<Event> {
    let mut remote = false;
    let mut refspecs = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        let option = arg.split_once('=').map_or(arg, |(option, _)| option);
        match option {
            "--repo" => {
                remote = true;
                if arg == "--repo" {
                    args.next()?;
                }
            }
            "-o" | "--push-option" | "--receive-pack" | "--exec" | "--recurse-submodules" => {
                if arg == option {
                    args.next()?;
                }
            }
            "--"
            | "-f"
            | "-u"
            | "-v"
            | "-q"
            | "--force"
            | "--verbose"
            | "--quiet"
            | "--set-upstream"
            | "--force-with-lease"
            | "--force-if-includes"
            | "--porcelain"
            | "--atomic"
            | "--signed"
            | "--no-signed"
            | "--no-verify"
            | "--progress"
            | "--follow-tags"
            | "--no-recurse-submodules" => (),
            _ if arg.starts_with('-') => return None,
            _ if remote => refspecs.push(arg.to_owned()),
            _ => remote = true,
        }
    }
    Some(Event::Push(refspecs))
}

async fn push_branches(cwd: &Path, refspecs: &[String]) -> BTreeSet<String> {
    let mut branches = BTreeSet::new();
    if (refspecs.is_empty()
        || refspecs
            .iter()
            .any(|spec| spec.trim_start_matches('+') == "HEAD"))
        && let Some(head) = git_output(cwd, &["symbolic-ref", "--quiet", "HEAD"]).await
    {
        if refspecs.is_empty()
            && let Some(reference) =
                git_output(cwd, &["for-each-ref", "--format=%(push:remoteref)", &head]).await
            && let Some(branch) = reference.strip_prefix("refs/heads/")
        {
            branches.insert(branch.to_owned());
        } else if let Some(branch) = head.strip_prefix("refs/heads/") {
            branches.insert(branch.to_owned());
        }
    }
    branches.extend(refspecs.iter().filter_map(|spec| {
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        let (source, destination) = spec.split_once(':').unwrap_or((spec, spec));
        if source.is_empty()
            || destination.is_empty()
            || destination == "HEAD"
            || destination.contains('*')
        {
            return None;
        }
        if destination.starts_with("refs/") {
            return destination.strip_prefix("refs/heads/").map(str::to_owned);
        }
        Some(destination.to_owned())
    }));
    branches
}
