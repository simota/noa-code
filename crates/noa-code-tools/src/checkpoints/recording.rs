use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use noa_code_core::file_lock::FileLock;
use serde::Deserialize;

use crate::{PermissionMode, PermissionRules, ProtectedPaths};

use super::storage::{file_lock, private_regular};
use super::{
    CHECKPOINT_BYTES, CHECKPOINT_FILES, Checkpoint, FileCheckpoints, MANIFEST_BYTES, Manifest,
    RETAINED_TURNS, Recording, Snapshot,
};

impl FileCheckpoints {
    pub fn recorded_workspace(path: &Path) -> io::Result<PathBuf> {
        #[derive(Deserialize)]
        struct Workspace {
            workspace: PathBuf,
        }
        let file = noa_code_core::read_path::open_canonical_regular_file(path)?;
        let metadata = file.metadata()?;
        if !private_regular(&metadata) || metadata.len() > MANIFEST_BYTES {
            return Err(io::Error::other("invalid private file checkpoint"));
        }
        let record: Workspace =
            serde_json::from_reader(io::BufReader::new(file.take(MANIFEST_BYTES + 1)))?;
        Ok(record.workspace)
    }

    pub fn new(
        directory: PathBuf,
        workspace: PathBuf,
        rules: Arc<PermissionRules>,
        mode: PermissionMode,
        protected: ProtectedPaths,
    ) -> Self {
        Self {
            directory,
            read_only_directory: None,
            workspace,
            rules,
            mode,
            protected,
            _temporary: None,
        }
    }

    pub fn temporary(
        read_only_directory: Option<PathBuf>,
        workspace: PathBuf,
        rules: Arc<PermissionRules>,
        mode: PermissionMode,
        protected: ProtectedPaths,
    ) -> io::Result<Self> {
        let directory = Arc::new(tempfile::tempdir()?);
        let mut store = Self::new(
            directory.path().join("checkpoints"),
            workspace,
            rules,
            mode,
            protected,
        );
        DirBuilder::new().mode(0o700).create(&store.directory)?;
        store.read_only_directory = read_only_directory;
        store._temporary = Some(directory);
        Ok(store)
    }

    pub fn begin(&self, id: &str, previous: Option<&str>) -> io::Result<Checkpoint> {
        self.begin_with_history(id, previous.into_iter())
    }

    pub fn begin_with_history<'a>(
        &self,
        id: &str,
        mut history: impl DoubleEndedIterator<Item = &'a str>,
    ) -> io::Result<Checkpoint> {
        let _lock = file_lock()?;
        let parent = self.directory.parent().expect("checkpoint state parent");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        match DirBuilder::new().mode(0o700).create(&self.directory) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let _store = self.lock_directory()?;
        let mut files = BTreeMap::new();
        let mut remaining = CHECKPOINT_BYTES;
        let previous = history.next_back();
        if let Some(prior) = previous.map(|id| self.load(id)).transpose()?.flatten() {
            for (path, old) in prior.files {
                if let Some(mut snapshot) = self.snapshot(&path, old.write, Some(&old))? {
                    let size = snapshot.size();
                    if size <= remaining {
                        snapshot.first = old.first;
                        files.insert(path, snapshot);
                        remaining -= size;
                    }
                }
            }
        }
        let path = Self::location(&self.directory, id)?;
        let activity = if self._temporary.is_none() {
            match fs::symlink_metadata(&path) {
                Ok(_) => return Err(io::Error::from(ErrorKind::AlreadyExists)),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let path = path.with_extension("activity");
            let mut temporary = tempfile::NamedTempFile::new_in(&self.directory)?;
            serde_json::to_writer(temporary.as_file_mut(), &self.workspace)?;
            temporary.as_file().sync_data()?;
            let activity = FileLock::shared(temporary.persist_noclobber(path)?)?;
            let now = SystemTime::now();
            let mut referenced = previous
                .into_iter()
                .chain(history.rev())
                .take(RETAINED_TURNS - 1)
                .collect::<BTreeSet<_>>();
            referenced.extend(
                files
                    .values()
                    .filter_map(|snapshot| snapshot.first.as_deref()),
            );
            for prior in referenced {
                let path = Self::location(&self.directory, prior)?.with_extension("activity");
                if let Some(file) = self.open_activity(&path)? {
                    file.set_modified(now)?;
                }
            }
            Some(activity)
        } else {
            None
        };
        self.save(
            &path,
            &Manifest {
                workspace: self.workspace.clone(),
                rolling: self._temporary.is_none(),
                files,
            },
            false,
        )?;
        Ok(Checkpoint(Arc::new(Recording {
            store: self.clone(),
            id: id.to_owned(),
            activity,
        })))
    }

    pub fn resume(&self, id: &str) -> io::Result<Option<Checkpoint>> {
        let _store = match self.lock_directory() {
            Ok(directory) => directory,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let activity = self.lock_activity(id)?;
        if self.load(id)?.is_none() {
            return Ok(None);
        }
        Ok(Some(Checkpoint(Arc::new(Recording {
            store: self.clone(),
            id: id.to_owned(),
            activity,
        }))))
    }
}

impl Checkpoint {
    pub(crate) fn record_change(
        &self,
        path: &Path,
        write: bool,
        install: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let store = &self.0.store;
        let _store = store.lock_directory()?;
        if let Some(activity) = &self.0.activity
            && store._temporary.is_none()
        {
            activity.set_modified(SystemTime::now())?;
        }
        let mut manifest = store
            .load(&self.0.id)?
            .ok_or_else(|| io::Error::other("file checkpoint data is missing"))?;
        let files = &mut manifest.files;
        if files.contains_key(path) {
            return install();
        }
        let Some(mut before) = store.snapshot(path, write, None)? else {
            return install();
        };
        if files.len() >= CHECKPOINT_FILES
            || before.size() + files.values().map(Snapshot::size).sum::<usize>() > CHECKPOINT_BYTES
        {
            return install();
        }
        if manifest.rolling && store._temporary.is_none() {
            before.first = Some(self.0.id.clone());
        }
        let record = FileCheckpoints::location(&store.directory, &self.0.id)?;
        files.insert(path.to_owned(), before);
        store.save(&record, &manifest, true)?;
        if let Err(error) = install() {
            manifest.files.remove(path);
            store.save(&record, &manifest, true)?;
            return Err(error);
        }
        Ok(())
    }
}
