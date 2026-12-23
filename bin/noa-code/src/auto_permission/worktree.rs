use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use futures_util::StreamExt;
use noa_code_tools::PermissionRules;
use noa_code_tools::hooks::{ShellAndLists, ShellStatement, shell_and_lists, shell_calls};
use serde_json::{Value, json};

use super::git_amend::{self, SessionCommits};
use crate::worktree::{WORKTREE_STATUS_TIMEOUT, WorktreeStatus, worktree_status};

const GIT_LOCATION_ENV: [&str; 5] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_CONFIG",
];

pub(super) async fn review_evidence(
    cwd: &Path,
    tool: &str,
    input: &Value,
    rules: Option<&PermissionRules>,
    commits: Option<&SessionCommits>,
) -> (Option<Value>, Option<Value>) {
    let Some(command) = input["command"]
        .as_str()
        .filter(|_| matches!(tool, "Bash" | "Monitor"))
    else {
        return (None, None);
    };
    let mut effect = ShellEffect::default();
    effect.scan(Some(cwd), command, git_environment_overridden(), 0);
    let rules = rules
        .filter(|rules| !rules.has_read_restrictions() && rules.shell_environment().is_empty());
    futures_util::future::join(
        status_for_review(cwd, effect.discards, rules),
        git_amend::review(cwd, effect.amendments, rules, commits),
    )
    .await
}

async fn status_for_review(
    cwd: &Path,
    effect: Targets,
    rules: Option<&PermissionRules>,
) -> Option<Value> {
    if effect.directories.is_empty() {
        return effect.unresolved.then_some(Value::Null);
    }
    let Some(rules) = rules else {
        return Some(Value::Null);
    };

    const PARALLEL_WORKTREE_PROBES: usize = 4;
    let single_directory = effect.directories.len() == 1;
    let includes_cwd = effect.directories.contains(cwd);
    let probes = futures_util::stream::iter(effect.directories)
        .map(|directory| async move { worktree_status(&directory, cwd, rules).await })
        .buffer_unordered(PARALLEL_WORKTREE_PROBES);
    let mut probes = std::pin::pin!(probes);
    let mut worktrees = BTreeMap::new();
    let mut unresolved = effect.unresolved;
    let completed = tokio::time::timeout(WORKTREE_STATUS_TIMEOUT, async {
        while let Some(result) = probes.next().await {
            if let Some((directory, root, status)) = result {
                let (_, existing) = worktrees
                    .entry(root)
                    .or_insert_with(|| (directory, WorktreeStatus::default()));
                existing.staged |= status.staged;
                existing.modified |= status.modified;
                existing.untracked |= status.untracked;
            } else {
                unresolved = true;
            }
        }
    })
    .await
    .is_ok();
    unresolved |= !completed;

    if worktrees.is_empty() {
        return Some(Value::Null);
    }
    if worktrees.len() == 1 && !unresolved {
        let (root, (directory, status)) = worktrees.into_iter().next().expect("one worktree");
        let directory = if single_directory { &directory } else { &root };
        return Some(status_json(status, (!includes_cwd).then_some(directory)));
    }
    let worktrees: Vec<_> = worktrees
        .into_iter()
        .map(|(root, (_, status))| status_json(status, Some(&root)))
        .collect();
    Some(json!({"worktrees":worktrees,"unresolved":unresolved}))
}

fn status_json(status: WorktreeStatus, directory: Option<&Path>) -> Value {
    let mut value = json!({
        "staged":status.staged,
        "modified":status.modified,
        "untracked":status.untracked
    });
    if let Some(directory) = directory {
        value["directory"] = json!(directory.to_string_lossy());
    }
    value
}

#[derive(Default)]
struct ShellEffect {
    discards: Targets,
    amendments: Targets,
}

#[derive(Default)]
pub(super) struct Targets {
    pub directories: BTreeSet<PathBuf>,
    pub unresolved: bool,
}

impl Targets {
    fn insert(&mut self, directory: Option<&Path>) {
        if let Some(directory) = directory {
            self.directories.insert(directory.to_owned());
        } else {
            self.unresolved = true;
        }
    }
}

impl ShellEffect {
    fn scan(&mut self, cwd: Option<&Path>, command: &str, git_overridden: bool, depth: usize) {
        if depth >= 8 {
            self.discards.insert(None);
            return;
        }
        if let Some(lists) = shell_and_lists(command) {
            self.scan_lists(cwd, lists, true, git_overridden, depth);
            return;
        }
        let (calls, complete) = shell_calls(command);
        let cwd = cwd.filter(|_| complete && !calls.iter().any(|call| may_change_directory(call)));
        let git_overridden = git_overridden
            || GIT_LOCATION_ENV
                .iter()
                .any(|variable| command.contains(&format!("{variable}=")));
        for call in calls {
            self.scan_call(cwd, &call, git_overridden, depth);
        }
    }

    fn scan_lists(
        &mut self,
        cwd: Option<&Path>,
        lists: ShellAndLists,
        mut track_cd: bool,
        mut git_overridden: bool,
        depth: usize,
    ) {
        if depth >= 8 {
            self.discards.insert(None);
            return;
        }
        let mut next_list_cwd = cwd.map(Path::to_owned);
        for list in lists {
            let mut and_cwd = next_list_cwd.clone();
            for statement in list {
                let (argv, calls) = match statement {
                    ShellStatement::Command {
                        argv,
                        calls,
                        substitutions,
                    } => {
                        for inner in substitutions {
                            self.scan_lists(
                                and_cwd.as_deref(),
                                inner,
                                track_cd,
                                git_overridden,
                                depth + 1,
                            );
                        }
                        (argv, calls)
                    }
                    ShellStatement::Subshell {
                        lists,
                        substitutions,
                    } => {
                        for inner in substitutions {
                            self.scan_lists(
                                and_cwd.as_deref(),
                                inner,
                                track_cd,
                                git_overridden,
                                depth + 1,
                            );
                        }
                        self.scan_lists(
                            and_cwd.as_deref(),
                            lists,
                            track_cd,
                            git_overridden,
                            depth + 1,
                        );
                        continue;
                    }
                };
                if argv
                    .iter()
                    .any(|word| word.starts_with("CDPATH=") || word.starts_with("PWD="))
                {
                    track_cd = false;
                }
                if let Some(args) = cd_args(&argv) {
                    and_cwd = track_cd
                        .then(|| cd_target(and_cwd.as_deref(), args))
                        .flatten();
                    if and_cwd != next_list_cwd {
                        next_list_cwd = None;
                    }
                    continue;
                }
                if calls.iter().any(|call| may_change_directory(call)) {
                    and_cwd = None;
                    next_list_cwd = None;
                    track_cd = false;
                }
                let shell_assignment = calls.is_empty()
                    || calls.iter().any(|call| {
                        matches!(
                            call[0].as_str(),
                            "declare" | "export" | "local" | "readonly" | "typeset"
                        )
                    });
                let git_assignment = argv
                    .iter()
                    .take_while(|word| shell_assignment || word.contains('='))
                    .any(|word| {
                        word.split_once('=')
                            .is_some_and(|(name, _)| GIT_LOCATION_ENV.contains(&name))
                    });
                git_overridden |= git_assignment && shell_assignment;
                for call in calls {
                    self.scan_call(
                        and_cwd.as_deref(),
                        &call,
                        git_overridden || git_assignment,
                        depth,
                    );
                }
            }
        }
    }

    fn scan_call(
        &mut self,
        cwd: Option<&Path>,
        call: &[String],
        git_overridden: bool,
        depth: usize,
    ) {
        let Some((program, args)) = call.split_first() else {
            return;
        };
        match Path::new(program)
            .file_name()
            .and_then(|name| name.to_str())
        {
            Some("git") => self.git(cwd, args, git_overridden),
            Some("rm" | "rmdir") if !args.is_empty() => self.discards.insert(cwd),
            Some("find") if args.iter().any(|arg| arg == "-delete") => self.discards.insert(cwd),
            Some("bash" | "sh" | "dash" | "zsh" | "ksh") => {
                if let Some(index) = args
                    .iter()
                    .take_while(|arg| arg.starts_with('-') && *arg != "--")
                    .position(|arg| !arg.starts_with("--") && arg.contains('c'))
                    && let Some(script) = args.get(index + 1)
                {
                    self.scan(cwd, script, git_overridden, depth + 1);
                }
            }
            _ => {}
        }
    }

    fn git(&mut self, cwd: Option<&Path>, args: &[String], overrides: bool) {
        let Some((directory, command, args)) = git_invocation(cwd, args, overrides) else {
            return;
        };
        let flags = args
            .iter()
            .map(String::as_str)
            .take_while(|arg| *arg != "--");
        let has = |options: &[&str]| flags.clone().any(|arg| options.contains(&arg));
        let short = |ch| {
            flags
                .clone()
                .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains(ch))
        };
        let discard = match command {
            "reset" => has(&["--hard", "--merge", "--keep"]),
            "clean" => !has(&["--dry-run"]) && !short('n'),
            "checkout" | "restore" => !has(&["--help"]),
            "switch" => has(&["--discard-changes", "--force"]) || short('f'),
            "stash" => args
                .first()
                .is_some_and(|arg| matches!(arg.as_str(), "drop" | "clear")),
            _ => false,
        };
        if discard {
            self.discards.insert(directory.as_deref());
        }
        if command == "commit" && commit_amend(args) == Some(true) {
            self.amendments.insert(directory.as_deref());
        }
    }
}

fn git_environment_overridden() -> bool {
    GIT_LOCATION_ENV
        .iter()
        .any(|name| std::env::var_os(name).is_some())
}

#[derive(Default)]
pub(super) struct GitOperations {
    pub commits: Vec<PathBuf>,
    pub pushes: Vec<PathBuf>,
}

pub(super) fn observed_git_operations(cwd: &Path, command: &str) -> Option<GitOperations> {
    if git_environment_overridden()
        || [
            "BASH_FUNC_git%%",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
        ]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
    {
        return None;
    }
    let mut operations = GitOperations::default();
    collect_git_operations(
        Some(cwd.to_owned()),
        shell_and_lists(command)?,
        &mut operations,
    )?;
    (!operations.commits.is_empty() || !operations.pushes.is_empty()).then_some(operations)
}

fn collect_git_operations(
    mut next_cwd: Option<PathBuf>,
    lists: ShellAndLists,
    operations: &mut GitOperations,
) -> Option<()> {
    const MAX_OBSERVED_OPERATIONS: usize = 16;
    for chain in lists {
        let mut cwd = next_cwd.clone();
        for statement in chain {
            match statement {
                ShellStatement::Subshell {
                    lists,
                    substitutions,
                } if substitutions.is_empty() => {
                    collect_git_operations(cwd.clone(), lists, operations)?;
                }
                ShellStatement::Command {
                    argv,
                    substitutions,
                    ..
                } if substitutions.is_empty() => {
                    if let Some(args) = cd_args(&argv) {
                        cwd = Some(cd_target(cwd.as_deref(), args)?);
                        if cwd != next_cwd {
                            next_cwd = None;
                        }
                        continue;
                    }
                    let (program, args) = argv.split_first()?;
                    if matches!(program.as_str(), ":" | "true" | "false")
                        && args.is_empty()
                        && std::env::var_os(format!("BASH_FUNC_{program}%%")).is_none()
                    {
                        continue;
                    }
                    if program != "git" {
                        return None;
                    }
                    let (directory, subcommand, args) =
                        git_invocation(cwd.as_deref(), args, false)?;
                    let directory = directory?;
                    if operations.commits.len() + operations.pushes.len() >= MAX_OBSERVED_OPERATIONS
                    {
                        return None;
                    }
                    match subcommand {
                        "commit" => {
                            commit_amend(args)?;
                            operations.commits.push(directory);
                        }
                        "push" => operations.pushes.push(directory),
                        "add" | "diff" | "status" => {}
                        _ => return None,
                    }
                }
                _ => return None,
            }
        }
    }
    Some(())
}

fn commit_amend(args: &[String]) -> Option<bool> {
    let mut amend = false;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--" => break,
            "--amend" => amend = true,
            "--no-amend" => amend = false,
            "--dry-run" | "--short" | "--porcelain" | "--long" | "--null" | "--help" => {
                return None;
            }
            "--message"
            | "--file"
            | "--reuse-message"
            | "--reedit-message"
            | "--template"
            | "--author"
            | "--date"
            | "--cleanup"
            | "--fixup"
            | "--squash"
            | "--trailer"
            | "--inter-hunk-context"
            | "--pathspec-from-file" => {
                args.next()?;
            }
            _ => {
                if let Some(short) = arg
                    .strip_prefix('-')
                    .filter(|short| !short.starts_with('-'))
                {
                    let mut chars = short.chars();
                    while let Some(flag) = chars.next() {
                        match flag {
                            'z' => return None,
                            'm' | 'F' | 'C' | 'c' | 't' => {
                                if chars.as_str().is_empty() {
                                    args.next()?;
                                }
                                break;
                            }
                            'u' | 'U' | 'S' => break,
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    Some(amend)
}

fn git_invocation<'a>(
    cwd: Option<&Path>,
    mut args: &'a [String],
    mut overrides: bool,
) -> Option<(Option<PathBuf>, &'a str, &'a [String])> {
    let mut directory = cwd.map(Path::to_owned);
    while let Some((arg, rest)) = args.split_first() {
        args = rest;
        match arg.as_str() {
            "--no-pager" | "-P" | "--no-optional-locks" => continue,
            "-C" => {
                let (path, rest) = args.split_first()?;
                args = rest;
                if dynamic_path(path) {
                    overrides = true;
                } else if !path.is_empty() {
                    directory = join_directory(directory.as_deref(), Path::new(path));
                }
            }
            "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env" => {
                overrides = true;
                args = args.split_first()?.1;
            }
            option if option.starts_with('-') => overrides = true,
            command => return Some((directory.filter(|_| !overrides), command, args)),
        }
    }
    None
}

fn cd_args(argv: &[String]) -> Option<&[String]> {
    let (program, args) = argv.split_first()?;
    let (program, args) = if matches!(program.as_str(), "builtin" | "command") {
        let args = if args
            .first()
            .is_some_and(|word| word == "--" || program == "command" && word == "-p")
        {
            &args[1..]
        } else {
            args
        };
        args.split_first()?
    } else {
        (program, args)
    };
    (program == "cd").then_some(args)
}

fn may_change_directory(argv: &[String]) -> bool {
    cd_args(argv).is_some()
        || argv.first().is_some_and(|word| {
            matches!(
                word.as_str(),
                "pushd" | "popd" | "." | "source" | "eval" | "trap" | "enable" | "shopt" | "alias"
            )
        })
}

fn cd_target(cwd: Option<&Path>, args: &[String]) -> Option<PathBuf> {
    let path = match args {
        [path] => path,
        [option, path] if matches!(option.as_str(), "--" | "-L" | "-P") => path,
        [option, end, path] if end == "--" && matches!(option.as_str(), "-L" | "-P") => path,
        _ => return None,
    };
    if path.is_empty()
        || path.starts_with('-')
        || dynamic_path(path)
        || std::env::var_os("BASH_FUNC_cd%%").is_some()
    {
        return None;
    }
    let explicit = path.starts_with('/') || path == "." || path.starts_with("./");
    if !explicit && std::env::var_os("CDPATH").is_some_and(|value| !value.is_empty()) {
        return None;
    }
    let path = Path::new(path);
    if path.components().any(|part| part == Component::ParentDir) {
        return None;
    }
    join_directory(cwd, path)
}

fn join_directory(cwd: Option<&Path>, path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        Some(path.to_owned())
    } else {
        Some(cwd?.join(path))
    }
}

fn dynamic_path(path: &str) -> bool {
    path.contains(['$', '`', '*', '?', '[', '{', '~'])
}
