use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use noa_code_tools::{TempDir, tempdir_in};

use super::{Job, new_file};
use crate::plugins::archives::{Archive, copy_archive};
use crate::settings;

pub(super) const CARRIED: &str = "carried-plugins";
const IDLE: &str = "idle-plugins";
const RESTORE: &str = "restore-idle-plugins";
const PATHS: &str = "paths.json";

pub(crate) enum Directory {
    Local(PathBuf),
    Archive(PathBuf),
}

pub(crate) fn loaded(roots: &[PathBuf], archives: &[Archive]) -> Vec<Directory> {
    roots
        .iter()
        .map(|root| {
            archives
                .iter()
                .find(|archive| archive.path() == root)
                .map_or_else(
                    || Directory::Local(root.clone()),
                    |archive| Directory::Archive(archive.zip_path()),
                )
        })
        .collect()
}

fn snapshot(dirs: &[Directory], staging: &Path, destination: &Path) -> io::Result<Vec<OsString>> {
    dirs.iter()
        .enumerate()
        .map(|(index, dir)| {
            let path = match dir {
                Directory::Local(path) => std::path::absolute(path)?,
                Directory::Archive(archive) => {
                    let filename = format!("{index}.zip");
                    copy_archive(archive, &staging.join(&filename))?;
                    destination.join(filename)
                }
            };
            Ok(path.into_os_string())
        })
        .collect()
}

pub(super) fn stage_carried(
    run: &Path,
    (roots, archives): (&[PathBuf], &[Archive]),
) -> io::Result<Option<(TempDir, Vec<OsString>)>> {
    if roots.is_empty() {
        return Ok(None);
    }
    let directory = run.join(CARRIED);
    DirBuilder::new().mode(0o700).create(&directory)?;
    let staging = tempdir_in(&directory)?;
    let paths = snapshot(&loaded(roots, archives), staging.path(), staging.path())?;
    let args = paths
        .into_iter()
        .map(|path| {
            let mut argument = OsString::from("--plugin-dir=");
            argument.push(path);
            argument
        })
        .collect();
    Ok(Some((staging, args)))
}

impl Job {
    pub(super) fn save_idle_plugin_dirs(&self, dirs: &[Directory]) -> io::Result<bool> {
        if dirs.is_empty() {
            return Ok(false);
        }
        let staging = tempdir_in(&self.directory)?;
        fs::set_permissions(staging.path(), fs::Permissions::from_mode(0o700))?;
        let destination = self.directory.join(IDLE);
        let paths = snapshot(dirs, staging.path(), &destination)?;
        serde_json::to_writer(new_file(&staging.path().join(PATHS))?, &paths)?;
        fs::rename(staging.path(), destination)?;
        Ok(true)
    }

    pub(super) fn request_plugin_restore(&self, run: &Path) -> io::Result<()> {
        if self.directory.join(IDLE).try_exists()? {
            new_file(&run.join(RESTORE))?;
        }
        Ok(())
    }

    pub(crate) fn restore_idle_plugin_dirs(&self) -> io::Result<Option<Vec<PathBuf>>> {
        if !self.path(RESTORE).try_exists()? {
            return Ok(None);
        }
        let directory = settings::private_directory(&self.directory.join(IDLE))?
            .ok_or_else(|| io::Error::other("Missing private idle plugin directory."))?;
        let bytes = settings::read_personal_file(&directory.join(PATHS), &directory)?
            .ok_or_else(|| io::Error::other("Missing saved idle plugin paths."))?;
        let paths: Vec<OsString> = serde_json::from_slice(&bytes)?;
        Ok(Some(paths.into_iter().map(PathBuf::from).collect()))
    }

    pub(super) fn clear_idle_plugin_dirs(&self) -> io::Result<()> {
        match fs::remove_dir_all(self.directory.join(IDLE)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}
