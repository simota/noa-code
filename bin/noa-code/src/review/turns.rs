use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

use super::comparison::Snapshot;

const MAX_TURNS: usize = 64;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const TURN_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Turns {
    entries: VecDeque<Turn>,
    active: bool,
    number: u64,
}

struct Turn {
    number: u64,
    files: BTreeMap<PathBuf, Vec<Edit>>,
    bytes: usize,
    limited: bool,
    snapshot: Option<Snapshot>,
}

struct Edit {
    before: Option<String>,
    after: String,
}

impl Turns {
    pub(super) fn begin(&mut self) {
        self.active = false;
    }

    pub(super) fn record(&mut self, path: &Path, versions: Option<(Option<&str>, &str)>) {
        if versions.is_some_and(|(before, after)| before == Some(after)) {
            return;
        }
        if !self.active {
            self.number += 1;
            self.entries.push_back(Turn {
                number: self.number,
                files: BTreeMap::new(),
                bytes: 0,
                limited: false,
                snapshot: None,
            });
            self.active = true;
        }
        let turn = self.entries.back_mut().expect("active diff turn");
        turn.record(path, versions);
        let mut bytes = self.entries.iter().map(|turn| turn.bytes).sum::<usize>();
        while self.entries.len() > MAX_TURNS || bytes > MAX_BYTES {
            bytes -= self.entries.pop_front().expect("old diff turn").bytes;
        }
    }

    pub(super) fn numbers(&self) -> Vec<u64> {
        self.entries.iter().map(|turn| turn.number).collect()
    }

    pub(super) fn snapshot(&mut self, number: u64) -> Option<Snapshot> {
        let turn = self.entries.iter_mut().find(|turn| turn.number == number)?;
        Some(
            turn.snapshot
                .get_or_insert_with(|| turn_patch(turn.number, &turn.files, turn.limited))
                .clone(),
        )
    }
}

impl Turn {
    fn record(&mut self, path: &Path, versions: Option<(Option<&str>, &str)>) {
        self.snapshot = None;
        let Some((before, after)) = versions else {
            self.limited = true;
            return;
        };
        if let Some(last) = self.files.get_mut(path).and_then(|edits| edits.last_mut())
            && before == Some(last.after.as_str())
        {
            let bytes = self.bytes - last.after.len() + after.len();
            if bytes <= TURN_BYTES {
                last.after = after.to_owned();
                self.bytes = bytes;
            } else {
                self.limited = true;
            }
        } else {
            let bytes =
                self.bytes + before.map_or(0, str::len) + after.len() + path.as_os_str().len();
            if bytes <= TURN_BYTES {
                self.files.entry(path.to_owned()).or_default().push(Edit {
                    before: before.map(str::to_owned),
                    after: after.to_owned(),
                });
                self.bytes = bytes;
            } else {
                self.limited = true;
            }
        }
    }
}

fn turn_patch(number: u64, files: &BTreeMap<PathBuf, Vec<Edit>>, mut limited: bool) -> Snapshot {
    let mut patch = String::new();
    for (path, edits) in files {
        let name = path.to_string_lossy();
        let old = quote(&format!("a/{name}"));
        let new = quote(&format!("b/{name}"));
        let before = if edits[0].before.is_none() {
            "/dev/null"
        } else {
            &old
        };
        let mut file = format!("diff --git {old} {new}\n--- {before}\n+++ {new}\n");
        let header = file.len();
        for edit in edits {
            let created = edit.before.is_none();
            let Some(hunks) = noa_code_tools::unified_hunks(
                edit.before.as_deref().unwrap_or_default(),
                &edit.after,
            ) else {
                limited = true;
                continue;
            };
            if created && hunks.is_empty() {
                file.push_str("New empty file\n");
            } else if !hunks.is_empty() {
                if file.len() > header {
                    file.push_str("Workspace changed between these edits.\n");
                }
                file.push_str(&hunks);
            }
        }
        if file.len() == header {
            continue;
        }
        if patch.len() + file.len() > super::DIFF_LIMIT as usize {
            limited = true;
            continue;
        }
        patch.push_str(&file);
    }
    Snapshot {
        title: if limited {
            format!("T{number} · Turn edits (partial)")
        } else {
            format!("T{number} · Turn edits")
        },
        patch,
        earlier: String::new(),
    }
}

fn quote(name: &str) -> String {
    if name
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
    {
        serde_json::to_string(name).expect("serializable path")
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_external_change_between_edits_does_not_appear_as_a_model_edit() {
        let file = Path::new("changes.txt");
        let mut turns = Turns::default();
        turns.record(file, Some((Some("before\n"), "first edit\n")));
        turns.record(file, Some((Some("shell change\n"), "later edit\n")));
        let patch = turns.snapshot(1).unwrap().patch;
        assert!(patch.contains("-before\n+first edit\n"), "{patch}");
        assert!(patch.contains("-shell change\n+later edit\n"), "{patch}");
        assert!(!patch.contains("+shell change"), "{patch}");
        assert_eq!(patch.matches("diff --git ").count(), 1);
    }
}
