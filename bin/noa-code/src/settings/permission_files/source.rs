use std::io;
use std::path::{Path, PathBuf};

use crate::settings::local::{LocalSettings, SettingsFile};

#[derive(Clone)]
pub(super) struct Source {
    pub(super) cwd: PathBuf,
    pub(super) path: PathBuf,
    pub(super) workspace: bool,
    pub(super) local: Option<LocalSettings>,
}

impl Source {
    pub(super) fn new(
        cwd: &Path,
        path: PathBuf,
        workspace: bool,
        local: Option<LocalSettings>,
    ) -> Self {
        Self {
            cwd: cwd.to_owned(),
            path,
            workspace,
            local,
        }
    }

    pub(super) fn anchor(&self) -> &Path {
        if self.workspace {
            &self.cwd
        } else {
            self.path.parent().expect("user settings directory")
        }
    }

    pub(super) fn open(&self) -> io::Result<SettingsFile> {
        let parent = self.path.parent().expect("permission settings directory");
        let name = self
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("permission settings filename");
        SettingsFile::open(parent, name, self.workspace)
    }
}
