use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::path::Path;

use super::storage::{file_lock, no_checkpoint};
use super::{FileCheckpoints, Original, Preview, RETAINED_TURNS, Restore, Restored, Snapshot};

impl FileCheckpoints {
    pub fn changes_since(&self, id: &str, timeline: &[String]) -> io::Result<Restore> {
        let recent = &timeline[timeline.len().saturating_sub(RETAINED_TURNS)..];
        let Some(start) = recent.iter().position(|key| key == id) else {
            return Err(no_checkpoint());
        };
        let _lock = file_lock()?;
        let _store = self.lock_directory().map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                no_checkpoint()
            } else {
                error
            }
        })?;
        let mut seen = BTreeSet::new();
        let mut changes = Vec::new();
        let mut active = Vec::new();
        for key in &recent[start..] {
            let activity = self.lock_activity(key)?;
            let Some(snapshot) = self.load(key)? else {
                return Err(no_checkpoint());
            };
            let mut files = Vec::new();
            for (path, before) in snapshot.files {
                if seen.insert(path.clone())
                    && !matches!(
                        self.snapshot(&path, before.write, Some(&before)),
                        Ok(Some(current)) if current.original == before.original
                    )
                {
                    files.push(path);
                }
            }
            if !files.is_empty() {
                changes.push((key.clone(), files));
                active.extend(activity);
            }
        }
        Ok(Restore {
            changes,
            _activity: active,
        })
    }

    pub fn preview(&self, plan: &Restore) -> io::Result<Preview> {
        let _lock = file_lock()?;
        let _store = self.lock_directory()?;
        let mut files = Vec::new();
        let mut line_changes = Some((0, 0));
        for (key, paths) in &plan.changes {
            let manifest = self.load(key)?.ok_or_else(no_checkpoint)?;
            for path in paths {
                files.push(path.clone());
                let Some(before) = manifest.files.get(path) else {
                    return Err(io::Error::other("file checkpoint changed since selection"));
                };
                if let Some(current) = self.snapshot(path, before.write, Some(before))? {
                    line_changes = line_changes.and_then(|(insertions, deletions)| {
                        let (added, removed) = changed_lines(
                            original_bytes(current.original.as_ref()),
                            original_bytes(before.original.as_ref()),
                        )?;
                        Some((insertions + added, deletions + removed))
                    });
                }
            }
        }
        Ok(Preview {
            files,
            line_changes,
        })
    }

    pub fn restore(&self, plan: Restore) -> io::Result<Restored> {
        let _lock = file_lock()?;
        let _store = self.lock_directory()?;
        let mut report = Restored::default();
        for (key, paths) in plan.changes {
            let manifest = self
                .load(&key)?
                .ok_or_else(|| io::Error::other("file checkpoint data is missing"))?;
            for path in paths {
                let before = manifest
                    .files
                    .get(&path)
                    .ok_or_else(|| io::Error::other("file checkpoint changed since selection"))?;
                match self.restore_file(&path, before) {
                    Ok(true) => report.files += 1,
                    Ok(false) => report.skipped += 1,
                    Err(error) => {
                        return Err(io::Error::other(format!(
                            "Restored {} files before {} failed: {error}",
                            report.files,
                            path.display()
                        )));
                    }
                };
            }
        }
        Ok(report)
    }

    fn restore_file(&self, path: &Path, before: &Snapshot) -> io::Result<bool> {
        let Some(target) = self.target(path, before.write, Some(before))? else {
            return Ok(false);
        };
        let current = match target.original() {
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::InvalidData | ErrorKind::PermissionDenied
                ) =>
            {
                return Ok(false);
            }
            result => result?,
        };
        if current != before.original {
            target.install(before.original.as_ref())?;
        }
        Ok(true)
    }
}

fn original_bytes(original: Option<&Original>) -> &[u8] {
    original.map_or(&[], |version| version.bytes.as_slice())
}

pub(super) fn changed_lines(current: &[u8], before: &[u8]) -> Option<(usize, usize)> {
    let current = std::str::from_utf8(current).ok()?;
    let before = std::str::from_utf8(before).ok()?;
    let mut left = current.split_inclusive('\n').collect::<Vec<_>>();
    let mut right = before.split_inclusive('\n').collect::<Vec<_>>();
    while !left.is_empty() && left.last() == right.last() {
        left.pop();
        right.pop();
    }
    let prefix = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let (left, right) = (&left[prefix..], &right[prefix..]);
    if left.is_empty() || right.is_empty() {
        return Some((right.len(), left.len()));
    }
    let (n, m) = (left.len() as isize, right.len() as isize);
    let limit = (n + m).min(2_048);
    let offset = limit + 1;
    let mut farthest = vec![0; (2 * limit + 3) as usize];
    for edits in 0..=limit {
        for diagonal in (-edits..=edits).step_by(2) {
            let index = (offset + diagonal) as usize;
            let mut x = if diagonal == -edits
                || diagonal != edits && farthest[index - 1] < farthest[index + 1]
            {
                farthest[index + 1]
            } else {
                farthest[index - 1] + 1
            };
            let mut y = x - diagonal;
            while x < n && y < m && left[x as usize] == right[y as usize] {
                x += 1;
                y += 1;
            }
            farthest[index] = x;
            if x >= n && y >= m {
                return Some((
                    ((edits + m - n) / 2) as usize,
                    ((edits + n - m) / 2) as usize,
                ));
            }
        }
    }
    None
}
