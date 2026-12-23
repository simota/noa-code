use std::cmp::Reverse;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct ReadDenials {
    pub(super) session: String,
    pub(super) entries: VecDeque<ReadDenial>,
}

impl ReadDenials {
    pub(super) fn record(&mut self, session: &str, id: &str, cwd: &Path, command: &str) {
        if self.session != session {
            self.entries.clear();
            self.session = session.to_owned();
        }
        if self.entries.iter().any(|entry| entry.id == id) {
            return;
        }
        if self.entries.len() == 64 {
            self.entries.pop_back();
        }
        self.entries.push_front(ReadDenial {
            id: id.to_owned(),
            cwd: cwd.to_owned(),
            command: command.to_owned(),
        });
    }

    pub(super) fn repeated(&self, session: &str, cwd: &Path) -> Vec<(String, usize)> {
        if self.session != session {
            return Vec::new();
        }
        let mut counts = BTreeMap::new();
        for entry in &self.entries {
            if entry.cwd == cwd {
                *counts.entry(&entry.command).or_insert(0) += 1;
            }
        }
        let mut suggestions = counts
            .into_iter()
            .filter(|&(_, count)| count >= 2)
            .map(|(command, count)| (command.clone(), count))
            .collect::<Vec<_>>();
        suggestions.sort_by_key(|(_, count)| Reverse(*count));
        suggestions
    }
}

pub(super) struct ReadDenial {
    id: String,
    cwd: PathBuf,
    command: String,
}
