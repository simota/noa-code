use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::worktree::Repository;

pub(super) type Directories = BTreeMap<String, BTreeSet<PathBuf>>;

pub(super) fn directories<'a>(
    cwd: &Path,
    session_directories: impl Iterator<Item = &'a Path>,
) -> io::Result<Directories> {
    let mut candidates = Directories::new();
    for entry in fs::read_dir(cwd)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir()
            && path.join(".git").exists()
            && Repository::open(&path).is_ok_and(|repo| repo.checkout == path)
        {
            add(&mut candidates, &path, None);
        }
    }
    if let Ok(repository) = Repository::open(cwd) {
        for (path, branch) in repository.nested_worktree_branches()? {
            add(&mut candidates, &path, branch.as_deref());
        }
    }
    for path in session_directories.filter(|path| path.is_dir()) {
        add(&mut candidates, path, None);
    }
    Ok(candidates)
}

fn add(candidates: &mut Directories, path: &Path, label: Option<&str>) {
    if let Some(basename) = path.file_name().and_then(|name| name.to_str())
        && !basename.contains(char::is_whitespace)
    {
        candidates
            .entry(label.unwrap_or(basename).to_owned())
            .or_default()
            .insert(path.to_owned());
    }
}
