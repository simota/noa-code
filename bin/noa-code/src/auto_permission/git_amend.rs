use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::Arc;

use noa_code_core::{ToolOutput, async_trait};
use noa_code_tools::PermissionRules;
use noa_code_tools::hooks::{BashObserver, BashRun, with_git_ref_trace};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe::Receiver;

use crate::worktree::{WORKTREE_STATUS_TIMEOUT, git, git_review_directory, metadata_identity};

use super::worktree::{Targets, observed_git_operations};

mod history;
mod push;
use history::Repository;
pub(crate) use history::{CommitHistory, SessionCommits};

enum PushSources {
    Traced(BTreeMap<PathBuf, Repository>),
    Single(Repository),
}

impl PushSources {
    fn accepted_tips<'a>(&self, trace: &'a [u8]) -> BTreeMap<Repository, BTreeSet<&'a str>> {
        match self {
            Self::Traced(repositories) => push::accepted_tips_by_repository(trace, repositories),
            Self::Single(repository) => {
                BTreeMap::from([(repository.clone(), push::accepted_tips(trace))])
            }
        }
    }

    fn record(&self) -> Value {
        match self {
            Self::Traced(repositories) => {
                json!({"repositories":repositories.iter().map(|(path, repo)| {
                json!([path.as_os_str().as_bytes(), repo.record()])
            }).collect::<Vec<_>>()})
            }
            Self::Single(repo) => json!({"single":repo.record()}),
        }
    }

    fn from_record(record: &Value) -> io::Result<Self> {
        let Some(single) = record.get("single") else {
            let rows: Vec<(Vec<u8>, Value)> =
                serde_json::from_value(record["repositories"].clone())?;
            let repositories = rows
                .into_iter()
                .map(|(path, repo)| {
                    Ok((
                        PathBuf::from(OsString::from_vec(path)),
                        Repository::from_record(&repo)?,
                    ))
                })
                .collect::<io::Result<_>>()?;
            return Ok(Self::Traced(repositories));
        };
        Repository::from_record(single).map(Self::Single)
    }
}

tokio::task_local! {
    static BASH_GIT_OBSERVATION: PendingObservation;
}

#[derive(Clone)]
pub(crate) struct PendingObservation {
    snapshot: Arc<GitSnapshot>,
    pub(crate) commits: SessionCommits,
}

impl PendingObservation {
    pub(crate) fn record(&self) -> Value {
        self.snapshot.record()
    }
}

pub(crate) fn pending_observation() -> Option<PendingObservation> {
    BASH_GIT_OBSERVATION.try_with(Clone::clone).ok()
}

pub(crate) struct GitSnapshot {
    heads: Vec<(PathBuf, HeadSnapshot)>,
    pushes: Option<PushSources>,
}

impl GitSnapshot {
    fn record(&self) -> Value {
        let heads = self.heads.iter().map(|(directory, head)| json!({
            "directory":directory.as_os_str().as_bytes(), "repository":head.repository.record(),
            "head":head.head, "reflog":head.reflog,
        })).collect::<Vec<_>>();
        json!({"heads":heads,"pushes":self.pushes.as_ref().map(PushSources::record)})
    }

    pub(crate) fn from_record(record: &Value) -> io::Result<Self> {
        let heads = record["heads"]
            .as_array()
            .ok_or_else(|| io::Error::other("Missing Bash Git snapshots"))?
            .iter()
            .map(|row| {
                let directory: Vec<u8> = serde_json::from_value(row["directory"].clone())?;
                let directory = PathBuf::from(OsString::from_vec(directory));
                let head: Option<String> = serde_json::from_value(row["head"].clone())?;
                if !directory.is_absolute() || head.as_deref().is_some_and(|head| !valid_oid(head))
                {
                    return Err(io::Error::other("Invalid Bash Git snapshot"));
                }
                Ok((
                    directory,
                    HeadSnapshot {
                        repository: Repository::from_record(&row["repository"])?,
                        head,
                        reflog: serde_json::from_value(row["reflog"].clone())?,
                    },
                ))
            })
            .collect::<io::Result<_>>()?;
        let pushes = record
            .get("pushes")
            .filter(|value| !value.is_null())
            .map(PushSources::from_record)
            .transpose()?;
        Ok(Self { heads, pushes })
    }

    pub(crate) async fn observe<T>(
        &self,
        work: impl Future<Output = T>,
    ) -> (T, Option<CommitHistory>) {
        let (output, trace) = capture_ref_trace(work, self.pushes.is_some()).await;
        let Some(trace) = trace.filter(|trace| !trace.is_empty()) else {
            return (output, None);
        };
        let mut confirmed = CommitHistory::default();
        if let Some(sources) = &self.pushes {
            for (repository, tips) in sources.accepted_tips(&trace) {
                if !tips.is_empty() {
                    confirmed
                        .pushed
                        .entry(repository)
                        .or_default()
                        .extend(tips.into_iter().map(str::to_owned));
                }
            }
        }
        let traced = traced_commits(&trace);
        if !traced.is_empty() {
            let _ = tokio::time::timeout(WORKTREE_STATUS_TIMEOUT, async {
                for (directory, before) in &self.heads {
                    if let Some(after) = HeadSnapshot::read(directory, MAX_REFLOG_ROWS).await
                        && let Some(commits) = after.created_since(before, &traced)
                    {
                        confirmed
                            .created
                            .entry(after.repository.clone())
                            .or_default()
                            .extend(commits.into_iter().map(str::to_owned));
                    }
                }
            })
            .await;
        }
        (output, Some(confirmed))
    }
}

pub(crate) struct CommitObserver {
    pub commits: SessionCommits,
    pub rules: Arc<PermissionRules>,
}

#[async_trait]
impl BashObserver for CommitObserver {
    async fn run(&self, cwd: &Path, command: &str, work: BashRun<'_>) -> ToolOutput {
        let before = async {
            if self.rules.has_read_restrictions() || std::env::var_os("GIT_TRACE_REFS").is_some() {
                return None;
            }
            let operations = observed_git_operations(cwd, command)?;
            let push_sources = if std::env::var_os("GIT_TRACE_PACKET").is_none() {
                push_sources(cwd, &operations.pushes, &self.rules).await
            } else {
                None
            };
            let mut worktrees = BTreeMap::new();
            for candidate in operations.commits {
                let (directory, root) = git_review_directory(&candidate, cwd, &self.rules).await?;
                worktrees.entry(root).or_insert(directory);
            }
            let mut snapshots = Vec::with_capacity(worktrees.len());
            for directory in worktrees.into_values() {
                let head = HeadSnapshot::read(&directory, REFLOG_ANCHOR_ROWS).await?;
                snapshots.push((directory, head));
            }
            (!snapshots.is_empty() || push_sources.is_some()).then_some(GitSnapshot {
                heads: snapshots,
                pushes: push_sources,
            })
        };
        let before = tokio::time::timeout(WORKTREE_STATUS_TIMEOUT, before)
            .await
            .ok()
            .flatten();
        let Some(snapshot) = before else {
            return work.await;
        };
        let snapshot = Arc::new(snapshot);
        let pending = PendingObservation {
            snapshot: snapshot.clone(),
            commits: self.commits.clone(),
        };
        let (output, evidence) = snapshot
            .observe(BASH_GIT_OBSERVATION.scope(pending, work))
            .await;
        record_evidence(&self.commits, evidence);
        output
    }
}

pub(crate) fn record_evidence(commits: &SessionCommits, evidence: Option<CommitHistory>) {
    if let Some(evidence) = evidence
        && let Err(error) = commits.record(evidence)
    {
        eprintln!("Cannot save Git session history: {error}");
    }
}

async fn push_sources(
    cwd: &Path,
    candidates: &[PathBuf],
    rules: &PermissionRules,
) -> Option<PushSources> {
    let mut sources = BTreeMap::new();
    for candidate in candidates {
        let (directory, root) = git_review_directory(candidate, cwd, rules).await?;
        if let std::collections::btree_map::Entry::Vacant(source) = sources.entry(root) {
            source.insert(repository(&directory).await?);
        }
    }
    let first = sources.values().next()?;
    if std::env::var_os("GIT_TRACE2_EVENT").is_none() {
        Some(PushSources::Traced(sources))
    } else if sources.values().all(|repository| repository == first) {
        Some(PushSources::Single(first.clone()))
    } else {
        None
    }
}

async fn capture_ref_trace<T>(
    work: impl Future<Output = T>,
    trace_push: bool,
) -> (T, Option<Vec<u8>>) {
    let Ok((reader, writer)) = io::pipe() else {
        return (work.await, None);
    };
    let Ok(reader) = Receiver::from_owned_fd(reader.into()) else {
        return (work.await, None);
    };
    let work = async { with_git_ref_trace(writer, trace_push, work).await };
    let mut work = std::pin::pin!(work);
    let mut trace = std::pin::pin!(read_ref_trace(reader));
    tokio::select! {
        output = &mut work => {
            let trace = tokio::time::timeout(WORKTREE_STATUS_TIMEOUT, trace).await.ok().flatten();
            (output, trace)
        }
        trace = &mut trace => (work.await, trace),
    }
}

async fn read_ref_trace(mut reader: Receiver) -> Option<Vec<u8>> {
    const MAX_TRACE_BYTES: usize = 1024 * 1024;
    let mut trace = Vec::new();
    let mut chunk = vec![0; 8192];
    let mut complete = true;
    loop {
        let read = reader.read(&mut chunk).await.ok()?;
        if read == 0 {
            return complete.then_some(trace);
        }
        complete &= trace.len() + read <= MAX_TRACE_BYTES;
        if complete {
            trace.extend_from_slice(&chunk[..read]);
        }
    }
}

fn traced_commits(trace: &[u8]) -> BTreeSet<&str> {
    let mut lines = trace.split(|byte| *byte == b'\n').filter_map(|line| {
        let (_, source) = std::str::from_utf8(line).ok()?.split_once(' ')?;
        let (location, message) = source.split_once(' ')?;
        let line_number = location.strip_prefix("refs/debug.c:")?;
        line_number.parse::<u32>().ok()?;
        Some(message.trim_start())
    });
    let mut commits = BTreeSet::new();
    while let Some(line) = lines.next() {
        if line != "transaction {" {
            continue;
        }
        let mut oid = None;
        let mut valid = true;
        for update in lines.by_ref().take_while(|line| *line != "}") {
            valid &= update
                .split_once(": ")
                .is_some_and(|(index, _)| index.parse::<u32>().is_ok());
            if let Some(head) = traced_head_update(update) {
                valid &= oid.replace(head).is_none();
            }
        }
        if lines.next() == Some("finish: 0")
            && valid
            && let Some(oid) = oid
        {
            commits.insert(oid);
        }
    }
    commits
}

fn traced_head_update(update: &str) -> Option<&str> {
    let (index, update) = update.split_once(": HEAD ")?;
    index.parse::<u32>().ok()?;
    let (hashes, details) = update.split_once(" (F=")?;
    let (old, new) = hashes.split_once(" -> ")?;
    let (_, action) = details.split_once(") \"")?;
    let action = action.strip_suffix('"')?;
    (valid_oid(old) && valid_oid(new) && old != new && is_commit_action(action.as_bytes()))
        .then_some(new)
}

fn valid_oid(oid: &str) -> bool {
    matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_commit_action(action: &[u8]) -> bool {
    [
        b"commit: ".as_slice(),
        b"commit (initial): ",
        b"commit (amend): ",
        b"commit (merge): ",
    ]
    .iter()
    .any(|prefix| action.starts_with(prefix))
}

const REFLOG_ANCHOR_ROWS: usize = 2;
const MAX_REFLOG_ROWS: usize = 64;

struct HeadSnapshot {
    repository: Repository,
    head: Option<String>,
    reflog: Vec<Vec<u8>>,
}

impl HeadSnapshot {
    async fn read(directory: &Path, limit: usize) -> Option<Self> {
        let repository = repository(directory).await?;
        let head = head(directory).await?;
        let reflog = if head.is_some() {
            let output = query(
                directory,
                &[
                    "reflog",
                    "show",
                    "--no-show-signature",
                    &format!("-{limit}"),
                    "--format=%H%x09%gs",
                    "HEAD",
                ],
            )
            .await?;
            if !output.status.success() {
                return None;
            }
            output
                .stdout
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .map(<[u8]>::to_vec)
                .collect()
        } else {
            Vec::new()
        };
        Some(Self {
            repository,
            head,
            reflog,
        })
    }

    fn created_since(&self, before: &Self, traced: &BTreeSet<&str>) -> Option<Vec<&str>> {
        let head = self.head.as_deref()?;
        if self.repository != before.repository {
            return None;
        }
        reflog_action(self.reflog.first()?, head)?;
        let new = if let Some(previous_head) = before.head.as_deref() {
            reflog_action(before.reflog.first()?, previous_head)?;
            let anchor = self
                .reflog
                .windows(before.reflog.len())
                .position(|rows| rows == before.reflog)?;
            &self.reflog[..anchor]
        } else {
            &self.reflog
        };
        let commits: Vec<_> = new
            .iter()
            .filter_map(|row| {
                let oid = std::str::from_utf8(row.get(..head.len())?).ok()?;
                let action = reflog_action(row, oid)?;
                (traced.contains(oid) && is_commit_action(action)).then_some(oid)
            })
            .collect();
        (!commits.is_empty()).then_some(commits)
    }
}

fn reflog_action<'a>(row: &'a [u8], head: &str) -> Option<&'a [u8]> {
    row.strip_prefix(head.as_bytes())?.strip_prefix(b"\t")
}

async fn repository(directory: &Path) -> Option<Repository> {
    let output = query(
        directory,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    if !output.status.success() {
        return None;
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(
        output.stdout.strip_suffix(b"\n")?,
    ));
    if !path.is_absolute() {
        return None;
    }
    let path = tokio::fs::canonicalize(path).await.ok()?;
    let metadata = tokio::fs::metadata(&path).await.ok()?;
    if !metadata.is_dir() {
        return None;
    }
    Some(metadata_identity(&metadata).map_or(Repository::Path(path), Repository::Identity))
}

async fn head(directory: &Path) -> Option<Option<String>> {
    let output = query(
        directory,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )
    .await?;
    if output.status.code() == Some(1) {
        return Some(None);
    }
    if !output.status.success() {
        return None;
    }
    let value = std::str::from_utf8(output.stdout.strip_suffix(b"\n")?).ok()?;
    valid_oid(value).then(|| Some(value.to_owned()))
}

async fn query(directory: &Path, args: &[&str]) -> Option<Output> {
    tokio::process::Command::from(git(directory))
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .ok()
}

pub(super) async fn review(
    cwd: &Path,
    targets: Targets,
    rules: Option<&PermissionRules>,
    commits: Option<&SessionCommits>,
) -> Option<Value> {
    if targets.directories.is_empty() {
        return targets.unresolved.then_some(Value::Null);
    }
    let Some(rules) = rules else {
        return Some(Value::Null);
    };
    let mut checks = BTreeMap::new();
    let mut unresolved = targets.unresolved;
    let completed = tokio::time::timeout(WORKTREE_STATUS_TIMEOUT, async {
        for directory in targets.directories {
            if let Some((root, status)) = amend_status(&directory, cwd, rules, commits).await {
                checks.insert(root, (directory == cwd, status));
            } else {
                unresolved = true;
            }
        }
    })
    .await
    .is_ok();
    unresolved |= !completed;
    if checks.is_empty() {
        return Some(Value::Null);
    }
    if checks.len() == 1 && !unresolved {
        let (root, (from_cwd, mut status)) = checks.into_iter().next().expect("one Git HEAD");
        if !from_cwd {
            status["directory"] = json!(root.to_string_lossy());
        }
        return Some(status);
    }
    let heads: Vec<_> = checks
        .into_iter()
        .map(|(root, (_, mut status))| {
            status["directory"] = json!(root.to_string_lossy());
            status
        })
        .collect();
    Some(json!({"heads":heads,"unresolved":unresolved}))
}

async fn amend_status(
    directory: &Path,
    cwd: &Path,
    rules: &PermissionRules,
    commits: Option<&SessionCommits>,
) -> Option<(PathBuf, Value)> {
    let (directory, root) = git_review_directory(directory, cwd, rules).await?;
    let repository = repository(&directory).await?;
    let current = head(&directory).await??;
    let refs = [
        "for-each-ref",
        "--count=1",
        "--format=1",
        "--contains",
        &current,
        "refs/remotes",
    ];
    let diff = [
        "diff",
        "--cached",
        "--quiet",
        "--no-ext-diff",
        "--no-textconv",
        "--",
    ];
    let (remote_ref, staged, pushed) = tokio::join!(
        query(&directory, &refs),
        query(&directory, &diff),
        pushed_in_session(&directory, &repository, &current, commits),
    );
    if head(&directory).await?.as_ref() != Some(&current) {
        return None;
    }
    let created = commits.is_some_and(|commits| commits.created(&repository, &current));
    let shared = remote_ref
        .filter(|output| output.status.success())
        .map(|output| !output.stdout.is_empty());
    let staged = staged.and_then(|output| match output.status.code() {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => None,
    });
    Some((
        root,
        json!({
            "head_created_in_session":created,
            "pushed_in_session":pushed,
            "reachable_from_remote_tracking_ref":shared,
            "staged":staged
        }),
    ))
}

async fn pushed_in_session(
    directory: &Path,
    repository: &Repository,
    head: &str,
    commits: Option<&SessionCommits>,
) -> Option<bool> {
    let tips = commits
        .map(|commits| commits.pushed(repository))
        .unwrap_or_default();
    if tips.contains(head) {
        return Some(true);
    }
    let mut complete = true;
    for tip in tips {
        let result = query(directory, &["merge-base", "--is-ancestor", head, &tip]).await;
        match result.and_then(|output| output.status.code()) {
            Some(0) => return Some(true),
            Some(1) => {}
            _ => complete = false,
        }
    }
    complete.then_some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_git_sequence_does_not_claim_an_unmatched_reflog_update() {
        let old = "a".repeat(40);
        let current = "b".repeat(40);
        let old_row = format!("{old}\tcommit (initial): fixture").into_bytes();
        let before = HeadSnapshot {
            repository: Repository::Path(PathBuf::from("fixture")),
            head: Some(old),
            reflog: vec![old_row.clone()],
        };
        let after = HeadSnapshot {
            repository: before.repository.clone(),
            head: Some(current.clone()),
            reflog: vec![
                format!("{current}\tcommit: unrelated").into_bytes(),
                old_row,
            ],
        };
        let unrelated = "c".repeat(40);
        assert_eq!(
            after.created_since(&before, &BTreeSet::from([unrelated.as_str()])),
            None
        );
    }

    #[tokio::test]
    async fn the_observer_supplies_the_pre_execution_snapshot_to_a_hosted_bash() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(&cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&[
            "-c",
            "user.name=Noa Test",
            "-c",
            "user.email=noa@example.invalid",
            "commit",
            "--allow-empty",
            "-qm",
            "before running Bash",
        ]);
        let previous = head(&cwd).await.unwrap().unwrap();
        let observer = CommitObserver {
            commits: SessionCommits::default(),
            rules: Arc::new(PermissionRules::default()),
        };
        let report = observer
            .run(
                &cwd,
                "git commit --allow-empty -qm carried",
                Box::pin(async {
                    let pending = pending_observation().expect("hosted Git observation");
                    let snapshot = GitSnapshot::from_record(&pending.record()).unwrap();
                    assert_eq!(snapshot.heads.len(), 1);
                    assert_eq!(snapshot.heads[0].0, cwd);
                    assert_eq!(snapshot.heads[0].1.head.as_deref(), Some(previous.as_str()));
                    let repo = repository(&cwd).await.unwrap();
                    assert!(snapshot.heads[0].1.repository == repo);
                    ToolOutput::ok("captured")
                }),
            )
            .await;
        assert_eq!(report.content, "captured");
    }
}
