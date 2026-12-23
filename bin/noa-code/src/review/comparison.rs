use std::collections::BTreeSet;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use noa_code_tools::PermissionRules;
use serde_json::Value;

use super::turns::Turns;
use super::{capture, diff_from, repository_diff, without_git_operation};
use crate::worktree::git;

const PREFERENCES: &str = "diff-bases.json";
pub(crate) const HEAD_TITLE: &str = "Changes against HEAD";

#[derive(Clone, Copy)]
enum Base {
    Session,
    Uncommitted,
    Branch,
}

impl Base {
    fn read(value: &Value) -> Option<Self> {
        Some(match value.as_str()? {
            "session" => Self::Session,
            "uncommitted" => Self::Uncommitted,
            "branch" => Self::Branch,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Uncommitted => "uncommitted",
            Self::Branch => "branch",
        }
    }

    fn advance(mut self, count: u8) -> Self {
        for _ in 0..count {
            self = match self {
                Self::Session => Self::Uncommitted,
                Self::Uncommitted => Self::Branch,
                Self::Branch => Self::Session,
            };
        }
        self
    }
}

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub(crate) title: String,
    pub(crate) patch: String,
    pub(crate) earlier: String,
}

pub(crate) struct View {
    pub(crate) turns: Vec<u64>,
    pub(crate) snapshot: Result<Option<Snapshot>, String>,
}

pub(crate) struct Workspace {
    cwd: PathBuf,
    initial: Mutex<Option<BTreeSet<String>>>,
    repository: Option<String>,
    remembered: Mutex<Option<Base>>,
    edited: AtomicBool,
    turns: Mutex<Turns>,
}

impl Workspace {
    pub(crate) fn new(cwd: PathBuf, rules: Option<&PermissionRules>) -> Self {
        let initial = initial_patches(&cwd, rules);
        let repository = repository_key(&cwd).ok();
        Self {
            cwd,
            initial: Mutex::new(initial),
            repository,
            remembered: Mutex::new(None),
            edited: AtomicBool::new(false),
            turns: Mutex::default(),
        }
    }

    pub(crate) fn reset(&self, rules: Option<&PermissionRules>) {
        let initial = initial_patches(&self.cwd, rules);
        *self.initial.lock().expect("session diff baseline") = initial;
        self.edited.store(false, Ordering::Relaxed);
        *self.turns.lock().expect("turn diffs") = Turns::default();
    }

    pub(crate) fn begin_turn(&self) {
        self.turns.lock().expect("turn diffs").begin();
    }

    pub(crate) fn note_edit(&self, path: &Path, versions: Option<(Option<&str>, &str)>) -> bool {
        let Ok(relative) = path.strip_prefix(&self.cwd) else {
            return false;
        };
        self.turns
            .lock()
            .expect("turn diffs")
            .record(relative, versions);
        self.repository.is_some() && !self.edited.swap(true, Ordering::Relaxed)
    }

    pub(crate) fn has_edits(&self) -> bool {
        self.edited.load(Ordering::Relaxed)
    }

    pub(crate) fn turn_numbers(&self, rules: Option<&PermissionRules>) -> Vec<u64> {
        if rules.is_some_and(PermissionRules::has_read_restrictions) {
            return Vec::new();
        }
        self.turns.lock().expect("turn diffs").numbers()
    }

    pub(crate) fn view(
        &self,
        rules: Option<&PermissionRules>,
        advance: u8,
        live: bool,
        turn: u64,
    ) -> View {
        let restricted = || rules.is_some_and(PermissionRules::has_read_restrictions);
        if restricted() {
            return View {
                turns: Vec::new(),
                snapshot: Err(super::RESTRICTED.into()),
            };
        }
        let mut history = self.turns.lock().expect("turn diffs");
        let turns = history.numbers();
        let snapshot = if turn == 0 {
            drop(history);
            self.snapshot(rules, advance, live)
        } else {
            history
                .snapshot(turn)
                .map(Some)
                .ok_or_else(|| format!("Turn T{turn} is no longer available."))
        };
        if restricted() {
            View {
                turns: Vec::new(),
                snapshot: Err(super::RESTRICTED.into()),
            }
        } else {
            View { turns, snapshot }
        }
    }

    pub(crate) fn snapshot(
        &self,
        rules: Option<&PermissionRules>,
        advance: u8,
        panel: bool,
    ) -> Result<Option<Snapshot>, String> {
        if rules.is_some_and(PermissionRules::has_read_restrictions) {
            return Err(super::RESTRICTED.into());
        }
        let default = if panel
            && self
                .initial
                .lock()
                .expect("session diff baseline")
                .is_some()
        {
            Base::Session
        } else {
            Base::Uncommitted
        };
        let base = self
            .choose(default, advance)
            .map_err(|error| format!("Cannot load the diff comparison: {error}"))?;
        if panel {
            without_git_operation(&self.cwd, rules, || self.read(base))
        } else {
            let snapshot = self.read(base);
            if rules.is_some_and(PermissionRules::has_read_restrictions) {
                return Err(super::RESTRICTED.into());
            }
            snapshot
                .map(Some)
                .map_err(|error| format!("Cannot show changes: {error}"))
        }
    }

    fn choose(&self, default: Base, advance: u8) -> io::Result<Base> {
        let config = crate::claude_config_dir();
        let mut remembered = self.remembered.lock().expect("diff comparison preference");
        let fallback = remembered.unwrap_or(default);
        let Some((config, repository)) = config.as_deref().zip(self.repository.as_deref()) else {
            let base = fallback.advance(advance);
            if advance != 0 {
                *remembered = Some(base);
            }
            return Ok(base);
        };
        if advance != 0 {
            let chosen = crate::settings::update_settings_file(config, PREFERENCES, |entries| {
                let base = entries
                    .get(repository)
                    .and_then(Base::read)
                    .unwrap_or(fallback)
                    .advance(advance);
                entries.insert(repository.to_owned(), base.name().into());
                Ok(base)
            })?;
            *remembered = Some(chosen);
            return Ok(chosen);
        }
        match config
            .canonicalize()
            .and_then(|dir| crate::settings::read_object(&dir.join(PREFERENCES), &dir))
        {
            Ok(entries) => Ok(entries
                .get(repository)
                .and_then(Base::read)
                .unwrap_or(fallback)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(fallback),
            Err(error) => Err(error),
        }
    }

    fn read(&self, base: Base) -> io::Result<Snapshot> {
        match base {
            Base::Session => {
                let initial = self.initial.lock().expect("session diff baseline");
                let initial = initial.as_ref().ok_or_else(|| {
                    io::Error::other("Git changes at the start of this session are unavailable")
                })?;
                let patch = repository_diff(&self.cwd)?;
                let (earlier, newer): (String, String) =
                    chunks(&patch).partition(|file| initial.contains(*file));
                Ok(Snapshot {
                    title: "Session changes".into(),
                    patch: newer,
                    earlier,
                })
            }
            Base::Uncommitted => Ok(Snapshot {
                title: HEAD_TITLE.into(),
                patch: repository_diff(&self.cwd)?,
                earlier: String::new(),
            }),
            Base::Branch => {
                let (reference, name) = default_branch(&self.cwd)?;
                let mut command = git(&self.cwd);
                command.args(["merge-base", "HEAD", &reference]);
                let base = capture(command, &self.cwd, 128, false)
                    .map_err(|_| io::Error::other(format!("No common Git ancestor with {name}")))?;
                let base = std::str::from_utf8(&base).map_err(io::Error::other)?.trim();
                Ok(Snapshot {
                    title: format!("Branch vs {name}"),
                    patch: diff_from(&self.cwd, base, &BTreeSet::new(), None)?,
                    earlier: String::new(),
                })
            }
        }
    }
}

fn initial_patches(cwd: &Path, rules: Option<&PermissionRules>) -> Option<BTreeSet<String>> {
    without_git_operation(cwd, rules, || repository_diff(cwd))
        .ok()
        .flatten()
        .map(|patch| chunks(&patch).map(str::to_owned).collect())
}

fn chunks(patch: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    patch
        .match_indices("\ndiff --git ")
        .map(|(index, _)| index + 1)
        .chain(std::iter::once(patch.len()))
        .filter_map(move |end| {
            let file = &patch[std::mem::replace(&mut start, end)..end];
            (!file.is_empty()).then_some(file)
        })
}

fn repository_key(cwd: &Path) -> io::Result<String> {
    let mut command = git(cwd);
    command.args(["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    let output = capture(command, cwd, 8192, false)?;
    let path = Path::new(std::ffi::OsStr::from_bytes(
        output.strip_suffix(b"\n").unwrap_or(&output),
    ));
    path.canonicalize()?
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("The Git repository path is not UTF-8"))
}

fn default_branch(cwd: &Path) -> io::Result<(String, String)> {
    let mut command = git(cwd);
    command.args([
        "for-each-ref",
        "--format=%(symref)",
        "refs/remotes/origin/HEAD",
        "refs/remotes/*/HEAD",
    ]);
    let remotes = capture(command, cwd, 8192, false)?;
    let remotes = std::str::from_utf8(&remotes).map_err(io::Error::other)?;
    if let Some(reference) = remotes
        .lines()
        .find(|line| line.starts_with("refs/remotes/origin/"))
        .or_else(|| {
            remotes
                .lines()
                .find(|line| line.starts_with("refs/remotes/"))
        })
    {
        return Ok((
            reference.to_owned(),
            reference.trim_start_matches("refs/remotes/").to_owned(),
        ));
    }
    for name in ["main", "master", "trunk"] {
        let reference = format!("refs/heads/{name}");
        let status = git(cwd)
            .args(["show-ref", "--verify", "--quiet", &reference])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            return Ok((reference, name.to_owned()));
        }
    }
    Err(io::Error::other(
        "The Git default branch could not be determined",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_comparison_promotes_a_preexisting_patch_when_it_changes() {
        let dir = noa_code_tools::tempdir().unwrap();
        let cwd = dir.path();
        let init = git(cwd).args(["init", "-q"]).output().unwrap();
        assert!(init.status.success(), "{init:?}");
        std::fs::write(cwd.join("later.txt"), "before\n").unwrap();
        std::fs::write(cwd.join("untouched.txt"), "earlier\n").unwrap();
        let workspace = Workspace::new(cwd.to_owned(), None);

        let first = workspace.read(Base::Session).unwrap();
        assert!(first.patch.is_empty());
        assert!(first.earlier.contains("+before\n"));
        assert!(first.earlier.contains("+earlier\n"));

        std::fs::write(cwd.join("later.txt"), "during\n").unwrap();
        let changed = workspace.read(Base::Session).unwrap();
        assert!(changed.patch.contains("+during\n"));
        assert!(!changed.patch.contains("untouched.txt"));
        assert!(changed.earlier.contains("+earlier\n"));
        assert!(!changed.earlier.contains("later.txt"));
    }
}
