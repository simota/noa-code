use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{Access, PermissionRules, normalize};

#[derive(Clone)]
pub struct WorktreePaths {
    pub origin: PathBuf,
    pub root: PathBuf,
}

impl WorktreePaths {
    pub fn in_origin(&self, path: &Path) -> Option<PathBuf> {
        Some(self.origin.join(path.strip_prefix(&self.root).ok()?))
    }

    pub fn in_worktree(&self, path: &Path) -> Option<PathBuf> {
        Some(self.root.join(path.strip_prefix(&self.origin).ok()?))
    }
}

impl PermissionRules {
    pub fn restrict_file_tools_to_workspace(&mut self, cwd: PathBuf) {
        self.restricted_file_root = Some(cwd);
    }

    pub fn add_eval_read_grants(
        &mut self,
        cwd: &Path,
        patterns: &[String],
    ) -> Result<(), &'static str> {
        if self.restricted_file_root.is_none() {
            return Err("eval read grants require restricted file tools");
        }
        for pattern in patterns {
            if !pattern.starts_with("//") {
                return Err("eval read grants require an absolute Read pattern starting with //");
            }
            self.eval_read_grants
                .add_permission(cwd, cwd, Some(pattern), Access::Allow)?;
        }
        Ok(())
    }

    pub fn directory_target(cwd: &Path, path: &Path) -> io::Result<PathBuf> {
        let requested = directory_input(cwd, path)?;
        let directory = requested.canonicalize()?;
        if !directory.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "expected a directory",
            ));
        }
        Ok(directory)
    }

    pub fn change_directory_target(&self, cwd: &Path, path: &Path) -> io::Result<PathBuf> {
        let denied = || {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "directory change denied by Claude Code settings",
            )
        };
        if self.any_rule_set(|rules| rules.cd.whole == Access::Deny) {
            return Err(denied());
        }
        let directory = Self::directory_target(cwd, path)?;
        if self
            .worktree
            .as_ref()
            .is_some_and(|root| !directory.starts_with(root))
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "directory is outside the isolated worktree",
            ));
        }
        if self.any_rule_set(|rules| {
            rules
                .cd
                .paths
                .iter()
                .any(|rule| rule.access == Access::Deny)
        }) {
            let spellings = directory_spellings(directory_input(cwd, path)?)?;
            if self.any_rule_set(|rules| {
                rules
                    .cd
                    .paths
                    .iter()
                    .filter(|rule| rule.access == Access::Deny)
                    .any(|rule| {
                        rule.matches_cd(&directory)
                            || spellings.iter().any(|path| rule.matches_cd(path))
                    })
            }) {
                return Err(denied());
            }
        }
        if self.any_rule_set(|rules| !rules.cd.permits_cd(&directory))
            || self.any_rule_set(|rules| !rules.project_cd.permits_cd(&directory))
        {
            return Err(denied());
        }
        Ok(directory)
    }

    pub fn add_directory(&self, cwd: &Path, path: &Path) -> io::Result<PathBuf> {
        let directory = Self::directory_target(cwd, path)?;
        self.grant_directory(cwd, &directory);
        Ok(directory)
    }

    pub fn restore_directory(&self, cwd: &Path, path: &Path) -> io::Result<()> {
        if Self::directory_target(cwd, path)? != path {
            return Err(io::Error::other("approved directory changed"));
        }
        if !path.starts_with(cwd) {
            self.grant_directory(cwd, path);
        }
        Ok(())
    }

    pub(crate) fn grant_directory(&self, cwd: &Path, directory: &Path) {
        let mut directories = self
            .additional_directories
            .write()
            .expect("working directories");
        let added = directory != cwd && !directories.iter().any(|path| path == directory);
        if added {
            directories.push(directory.to_owned());
        }
        let restored = self
            .session
            .write()
            .expect("session permissions")
            .removed_directories
            .remove(directory);
        if added || restored {
            self.directory_changes.send_modify(|_| {});
        }
    }

    pub(crate) fn remove_workspace_directory(&self, directory: &Path) {
        let removed = self
            .session
            .write()
            .expect("session permissions")
            .removed_directories
            .insert(directory.to_owned());
        if removed {
            self.directory_changes.send_modify(|_| {});
        }
    }

    pub(crate) fn directory_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.directory_changes.subscribe()
    }

    pub fn additional_directories(&self) -> Vec<PathBuf> {
        let additional = self
            .additional_directories
            .read()
            .expect("working directories");
        let session = self.session.read().expect("session permissions");
        let settings = self.settings.read().expect("file permissions");
        let mut roots = Vec::new();
        for root in settings
            .combined
            .directories
            .iter()
            .chain(additional.iter())
            .chain(&session.directories)
        {
            if !session.removed_directories.contains(root) && !roots.contains(root) {
                roots.push(root.clone());
            }
        }
        roots
    }

    pub(crate) fn contains_workspace_path(&self, cwd: &Path, path: &Path) -> bool {
        let additional = self
            .additional_directories
            .read()
            .expect("working directories");
        let session = self.session.read().expect("session permissions");
        let settings = self.settings.read().expect("file permissions");
        let covers = |path: &Path| {
            path.starts_with(cwd)
                || additional
                    .iter()
                    .chain(&settings.combined.directories)
                    .chain(&session.directories)
                    .any(|directory| {
                        !session.removed_directories.contains(directory)
                            && path.starts_with(directory)
                    })
        };
        covers(path)
            || self
                .worktree_paths
                .as_ref()
                .and_then(|paths| paths.in_origin(path))
                .is_some_and(|origin| covers(&origin))
    }

    pub(super) fn in_workspace(&self, cwd: &Path, requested: &Path, actual: &Path) -> bool {
        self.contains_workspace_path(cwd, &normalize(requested))
            && self.contains_workspace_path(cwd, actual)
    }

    pub fn restrict_worktree(&mut self, worktree: PathBuf) {
        self.worktree = Some(worktree);
    }

    pub fn for_subagent_worktree(&self, paths: WorktreePaths) -> Self {
        let mut rules = self.clone();
        rules.restrict_worktree(paths.root.clone());
        rules.worktree_paths = Some(Arc::new(paths));
        rules
    }

    pub fn isolated_worktree(&self) -> bool {
        self.worktree.is_some()
    }

    pub(crate) fn worktree(&self) -> Option<&Path> {
        self.worktree.as_deref()
    }

    pub(crate) fn worktree_allows_write(&self, requested: &Path, actual: &Path) -> bool {
        self.worktree
            .as_ref()
            .is_none_or(|root| normalize(requested).starts_with(root) && actual.starts_with(root))
    }
}

pub(super) fn directory_input(cwd: &Path, path: &Path) -> io::Result<PathBuf> {
    if let Ok(relative) = path.strip_prefix("~") {
        std::env::home_dir()
            .map(|home| home.join(relative))
            .ok_or_else(|| io::Error::other("home directory is unavailable"))
    } else {
        Ok(cwd.join(path))
    }
}

pub(super) fn directory_spellings(mut path: PathBuf) -> io::Result<Vec<PathBuf>> {
    let mut spellings = Vec::new();
    for _ in 0..=40 {
        spellings.push(normalize(&path));
        let mut prefix = PathBuf::new();
        let mut components = path.components();
        let mut next = None;
        while let Some(component) = components.next() {
            prefix.push(component);
            if prefix.symlink_metadata()?.file_type().is_symlink() {
                let target = prefix.read_link()?;
                prefix.pop();
                next = Some(prefix.join(target).join(components.as_path()));
                break;
            }
        }
        match next {
            Some(resolved) => path = resolved,
            None => return Ok(spellings),
        }
    }
    Err(io::Error::other("too many directory symlinks"))
}
