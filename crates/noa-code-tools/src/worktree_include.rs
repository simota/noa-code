use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

pub struct WorktreeIncludes {
    files: Gitignore,
    explicit_prefixes: Gitignore,
    leading_names: Gitignore,
}

impl WorktreeIncludes {
    pub fn read(root: &Path) -> io::Result<Option<Self>> {
        let path = root.join(".worktreeinclude");
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let contents = fs::read_to_string(path)?;
        let mut files = GitignoreBuilder::new("");
        let mut explicit_prefixes = GitignoreBuilder::new("");
        let mut leading_names = GitignoreBuilder::new("");
        for line in contents.lines().filter(|line| !line.starts_with('#')) {
            files.add_line(None, line).map_err(io::Error::other)?;
            if line.starts_with('!') {
                continue;
            }
            let pattern = line.trim_end_matches('/').trim_start_matches('/');
            if let Some(tail) = pattern.strip_prefix("**/") {
                let first = tail.split('/').next().unwrap_or_default();
                if !first.trim_matches(['*', '?']).is_empty() {
                    leading_names
                        .add_line(None, &format!("**/{first}/"))
                        .map_err(io::Error::other)?;
                }
            } else if let Some((first, _)) = pattern.split_once('/')
                && !first.trim_matches(['*', '?']).is_empty()
            {
                for (index, _) in pattern.match_indices('/') {
                    explicit_prefixes
                        .add_line(None, &format!("/{}/", &pattern[..index]))
                        .map_err(io::Error::other)?;
                }
            }
        }
        let files = files.build().map_err(io::Error::other)?;
        if files.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            files,
            explicit_prefixes: explicit_prefixes.build().map_err(io::Error::other)?,
            leading_names: leading_names.build().map_err(io::Error::other)?,
        }))
    }

    pub fn matches(&self, path: &Path) -> bool {
        path.ancestors().skip(1).any(|directory| {
            !directory.as_os_str().is_empty() && self.files.matched(directory, true).is_ignore()
        }) || self.files.matched(path, false).is_ignore()
    }

    pub fn enters_directory(&self, path: &Path) -> bool {
        self.files.matched(path, true).is_ignore()
            || self.explicit_prefixes.matched(path, true).is_ignore()
            || self
                .leading_names
                .matched_path_or_any_parents(path, true)
                .is_ignore()
    }

    pub fn copy_file(source_root: &Path, worktree: &Path, path: &Path) -> io::Result<()> {
        let source = source_root.join(path);
        let metadata = match source.symlink_metadata() {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        if source.canonicalize()? != source {
            return Ok(());
        }
        let destination = worktree.join(path);
        let parent = destination.parent().expect("worktree file has a parent");
        let mut directory = worktree.to_path_buf();
        for part in path.parent().expect("relative file has a parent") {
            directory.push(part);
            match fs::create_dir(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    if !directory.symlink_metadata()?.is_dir() {
                        return Ok(());
                    }
                }
                Err(error) => return Err(error),
            }
        }
        match destination.symlink_metadata() {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut source = File::open(source)?;
        let mut temporary = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o600))
            .tempfile_in(parent)?;
        io::copy(&mut source, &mut temporary)?;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(
                metadata.permissions().mode() & 0o777,
            ))?;
        match temporary.persist_noclobber(destination) {
            Ok(_) => Ok(()),
            Err(error) if error.error.kind() == ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error.error),
        }
    }
}
