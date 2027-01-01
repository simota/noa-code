use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde_json::{Value, json};

use crate::edit_patch;
use crate::hooks::shell_calls;

const MAX_CHANGED_FILES: usize = 200;
const MAX_DIFF_FILES: usize = 5;
const MAX_INLINE_FILE_BYTES: usize = 256 * 1024;

struct RepoActivity {
    active: usize,
    shared_generation: u64,
}

static ACTIVE_REPOS: LazyLock<Mutex<HashMap<PathBuf, RepoActivity>>> =
    LazyLock::new(Mutex::default);

pub(crate) struct BashEditDiff {
    state: DiffState,
}

enum DiffState {
    Skipped,
    Tracked {
        root: PathBuf,
        before: BTreeMap<PathBuf, FileSnapshot>,
        shared_generation: u64,
        shared_at_start: bool,
    },
}

#[derive(Clone, PartialEq, Eq)]
struct FileSnapshot {
    exists: bool,
    hash: Option<u64>,
    text: Option<String>,
}

impl BashEditDiff {
    pub(crate) fn start(cwd: &Path, command: &str) -> Option<Self> {
        let root = git_root(cwd)?;
        if moves_working_tree(command) {
            return Some(Self {
                state: DiffState::Skipped,
            });
        }
        let (shared_generation, shared_at_start) = {
            let mut map = ACTIVE_REPOS.lock().expect("active git repos");
            let entry = map.entry(root.clone()).or_insert(RepoActivity {
                active: 0,
                shared_generation: 0,
            });
            entry.active += 1;
            let shared = entry.active > 1;
            if shared {
                entry.shared_generation += 1;
            }
            (entry.shared_generation, shared)
        };
        let before = match snapshot_repo(&root) {
            Ok(snapshot) => snapshot,
            Err(()) => {
                release_repo(&root);
                return None;
            }
        };
        Some(Self {
            state: DiffState::Tracked {
                root,
                before,
                shared_generation,
                shared_at_start,
            },
        })
    }

    pub(crate) fn finish(self) -> Option<Value> {
        match self.state {
            DiffState::Skipped => Some(json!({"skipped": true})),
            DiffState::Tracked {
                root,
                before,
                shared_generation,
                shared_at_start,
            } => {
                let shared = shared_at_start || release_repo_was_shared(&root, shared_generation);
                let Ok(after) = snapshot_repo(&root) else {
                    return Some(json!({"unavailable": true}));
                };
                let mut candidates = BTreeSet::new();
                candidates.extend(before.keys().cloned());
                candidates.extend(after.keys().cloned());

                let mut changed_files = Vec::new();
                let mut created_files = Vec::new();
                let mut deleted_files = Vec::new();
                let mut files = Vec::new();

                for rel in candidates {
                    let abs = root.join(&rel);
                    let before_snap = before.get(&rel);
                    let after_snap = after.get(&rel);
                    let changed = match (before_snap, after_snap) {
                        (Some(b), Some(a)) => b.exists != a.exists || b.hash != a.hash,
                        (None, Some(_)) | (Some(_), None) => true,
                        (None, None) => false,
                    };
                    if !changed {
                        continue;
                    }
                    let abs_str = abs.to_string_lossy().into_owned();
                    let existed_before = match before_snap {
                        Some(snap) => snap.exists,
                        None => git_head_exists(&root, &rel),
                    };
                    let exists_after = match after_snap {
                        Some(snap) => snap.exists,
                        None => abs.is_file(),
                    };
                    let created = !existed_before && exists_after;
                    let deleted = existed_before && !exists_after;

                    if changed_files.len() < MAX_CHANGED_FILES {
                        if created {
                            created_files.push(abs_str.clone());
                        }
                        if deleted {
                            deleted_files.push(abs_str.clone());
                        }
                        changed_files.push(abs_str.clone());
                    }

                    if files.len() < MAX_DIFF_FILES {
                        let old_text = match before_snap {
                            Some(snap) => snap.text.clone().unwrap_or_default(),
                            None => git_head_text(&root, &rel).unwrap_or_default(),
                        };
                        let new_text = match after_snap {
                            Some(snap) => snap.text.clone().unwrap_or_default(),
                            None => read_text_capped(&abs).unwrap_or_default(),
                        };
                        let hunks = edit_patch::write_patch(&old_text, &new_text);
                        let mut entry = json!({
                            "filePath": abs_str,
                            "hunks": hunks,
                        });
                        if created {
                            entry["created"] = json!(true);
                        }
                        if deleted {
                            entry["deleted"] = json!(true);
                        }
                        files.push(entry);
                    }
                }

                if changed_files.is_empty() {
                    return None;
                }
                let mut diff = json!({
                    "changedFiles": changed_files,
                    "files": files,
                });
                if !created_files.is_empty() {
                    diff["createdFiles"] = json!(created_files);
                }
                if !deleted_files.is_empty() {
                    diff["deletedFiles"] = json!(deleted_files);
                }
                let more = changed_files.len().saturating_sub(files.len());
                if more > 0 {
                    diff["moreFiles"] = json!(more);
                }
                if shared {
                    diff["shared"] = json!(true);
                }
                Some(diff)
            }
        }
    }
}

fn release_repo(root: &Path) {
    let mut map = ACTIVE_REPOS.lock().expect("active git repos");
    if let Some(entry) = map.get_mut(root) {
        entry.active = entry.active.saturating_sub(1);
        if entry.active == 0 {
            map.remove(root);
        }
    }
}

fn release_repo_was_shared(root: &Path, start_generation: u64) -> bool {
    let mut map = ACTIVE_REPOS.lock().expect("active git repos");
    let Some(entry) = map.get_mut(root) else {
        return false;
    };
    let shared = entry.shared_generation != start_generation || entry.active > 1;
    entry.active = entry.active.saturating_sub(1);
    if entry.active == 0 {
        map.remove(root);
    }
    shared
}

fn git_root(cwd: &Path) -> Option<PathBuf> {
    let output = noa_code_core::credential_free_command("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

fn snapshot_repo(root: &Path) -> Result<BTreeMap<PathBuf, FileSnapshot>, ()> {
    let output = noa_code_core::credential_free_command("git")
        .arg("-C")
        .arg(root)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "-uall",
            "--ignore-submodules=all",
        ])
        .output()
        .map_err(|_| ())?;
    if !output.status.success() {
        return Err(());
    }
    let mut snapshot = BTreeMap::new();
    let mut parts = output.stdout.split(|&byte| byte == 0);
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let status_x = entry[0];
        let status_y = entry[1];
        let path_bytes = &entry[3..];
        let rel = PathBuf::from(String::from_utf8_lossy(path_bytes).into_owned());
        if (matches!(status_x, b'R' | b'C') || matches!(status_y, b'R' | b'C'))
            && let Some(orig) = parts.next()
        {
            let orig_rel = PathBuf::from(String::from_utf8_lossy(orig).into_owned());
            snapshot.insert(orig_rel.clone(), file_snapshot(&root.join(&orig_rel)));
        }
        snapshot.insert(rel.clone(), file_snapshot(&root.join(&rel)));
    }
    Ok(snapshot)
}

fn file_snapshot(path: &Path) -> FileSnapshot {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return FileSnapshot {
            exists: false,
            hash: None,
            text: None,
        };
    };
    if !metadata.is_file() {
        return FileSnapshot {
            exists: metadata.file_type().is_symlink(),
            hash: None,
            text: None,
        };
    }
    let Ok(bytes) = std::fs::read(path) else {
        return FileSnapshot {
            exists: true,
            hash: None,
            text: None,
        };
    };
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let hash = Some(hasher.finish());
    let text = (bytes.len() <= MAX_INLINE_FILE_BYTES)
        .then(|| String::from_utf8(bytes).ok())
        .flatten();
    FileSnapshot {
        exists: true,
        hash,
        text,
    }
}

fn read_text_capped(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    (bytes.len() <= MAX_INLINE_FILE_BYTES)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}

fn git_head_exists(root: &Path, rel: &Path) -> bool {
    let spec = format!("HEAD:{}", rel.to_string_lossy());
    noa_code_core::credential_free_command("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "-e", &spec])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn git_head_text(root: &Path, rel: &Path) -> Option<String> {
    let spec = format!("HEAD:{}", rel.to_string_lossy());
    let output = noa_code_core::credential_free_command("git")
        .arg("-C")
        .arg(root)
        .args(["show", &spec])
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.len() > MAX_INLINE_FILE_BYTES {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn moves_working_tree(command: &str) -> bool {
    let (calls, _) = shell_calls(command);
    for call in calls {
        let Some((program, args)) = call.split_first() else {
            continue;
        };
        let exe = program.rsplit('/').next().unwrap_or(program);
        if exe != "git" {
            continue;
        }
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            if matches!(arg.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree") {
                let _ = iter.next();
                continue;
            }
            if arg.starts_with('-') {
                continue;
            }
            if matches!(
                arg.as_str(),
                "checkout"
                    | "switch"
                    | "stash"
                    | "reset"
                    | "merge"
                    | "rebase"
                    | "cherry-pick"
                    | "pull"
                    | "restore"
            ) {
                return true;
            }
            break;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn bash_edit_diff_records_modified_created_deleted_and_skips_git_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git(&root, &["init", "-q"]);
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Test"]);
        std::fs::write(root.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(root.join("gone.txt"), "bye\n").unwrap();
        std::fs::write(root.join(".gitignore"), "ignored.log\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);

        let skipped = BashEditDiff::start(&root, "git checkout -- tracked.txt")
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(skipped["skipped"], true);

        let tracker = BashEditDiff::start(&root, "sed -i ...").unwrap();
        std::fs::write(root.join("tracked.txt"), "one\nchanged\n").unwrap();
        std::fs::write(root.join("created.txt"), "hello\n").unwrap();
        std::fs::remove_file(root.join("gone.txt")).unwrap();
        std::fs::write(root.join("ignored.log"), "secret\n").unwrap();

        let diff = tracker.finish().unwrap();
        let changed = diff["changedFiles"].as_array().unwrap();
        assert!(changed.contains(&json!(root.join("tracked.txt").to_string_lossy())));
        assert!(changed.contains(&json!(root.join("created.txt").to_string_lossy())));
        assert!(changed.contains(&json!(root.join("gone.txt").to_string_lossy())));
        assert!(!changed.contains(&json!(root.join("ignored.log").to_string_lossy())));
        assert_eq!(
            diff["createdFiles"],
            json!([root.join("created.txt").to_string_lossy()])
        );
        assert_eq!(
            diff["deletedFiles"],
            json!([root.join("gone.txt").to_string_lossy()])
        );
        assert_eq!(diff["files"].as_array().unwrap().len(), 3);
    }
}
