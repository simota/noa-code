use super::*;
use noa_code_core::file_lock::{FileLock, LockError};

#[derive(Deserialize, Serialize)]
struct Window {
    copies: usize,
    checkpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending: Vec<String>,
}

impl FileCheckpoints {
    pub fn publish_window<'a>(
        &self,
        history: impl DoubleEndedIterator<Item = &'a str>,
    ) -> io::Result<()> {
        if self._temporary.is_some() {
            return Ok(());
        }
        let recent = history.rev().take(RETAINED_TURNS + 1).collect::<Vec<_>>();
        let Some(&head) = recent.first() else {
            return Ok(());
        };
        let directory = self.lock_directory()?;
        let root = bound_directory(&directory, &self.directory);
        let head_path = window_path(&root, head)?;
        if read_window(&head_path, head)?.is_some() {
            return Ok(());
        }
        let previous = recent
            .get(1)
            .map(|&id| -> io::Result<_> {
                let path = window_path(&root, id)?;
                let window = read_window(&path, id)?;
                Ok(window.map(|window| (path, window)))
            })
            .transpose()?
            .flatten();
        let mut window = Window {
            copies: 1,
            checkpoints: recent
                .iter()
                .take(RETAINED_TURNS)
                .map(|id| (*id).to_owned())
                .collect(),
            pending: previous
                .as_ref()
                .map_or_else(Vec::new, |(_, window)| window.pending.clone()),
        };
        write_window(&directory, &root, &head_path, &window, false)?;
        let mut retired = window
            .pending
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if let Some((path, mut previous)) = previous {
            if previous.copies > 1 {
                previous.copies -= 1;
                write_window(&directory, &root, &path, &previous, true)?;
            } else {
                fs::remove_file(path)?;
                retired.extend(recent.get(RETAINED_TURNS).copied());
                directory.sync_all()?;
            }
        }
        let mut pending = Vec::new();
        for expired in retired {
            if !is_referenced(&root, expired)? && !self.discard_window_backup(&root, expired)? {
                pending.push(expired.to_owned());
            }
        }
        if pending != window.pending {
            window.pending = pending;
            write_window(&directory, &root, &head_path, &window, true)?;
        }
        Ok(())
    }

    pub fn copy_window<T>(
        directory: &Path,
        head: &str,
        copy: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let guard = match Self::lock_at(directory) {
            Ok(guard) => guard,
            Err(error) if error.kind() == ErrorKind::NotFound => return copy(),
            Err(error) => return Err(error),
        };
        let root = bound_directory(&guard, directory);
        let path = window_path(&root, head)?;
        let Some(mut window) = read_window(&path, head)? else {
            return copy();
        };
        window.copies = window
            .copies
            .checked_add(1)
            .ok_or_else(|| io::Error::other("too many copies of the file checkpoint window"))?;
        write_window(&guard, &root, &path, &window, true)?;
        match copy() {
            Ok(value) => Ok(value),
            Err(error) => {
                window.copies -= 1;
                write_window(&guard, &root, &path, &window, true)?;
                Err(error)
            }
        }
    }

    fn discard_window_backup(&self, root: &Path, id: &str) -> io::Result<bool> {
        let path = Self::location(root, id)?;
        let activity_path = path.with_extension("activity");
        let Some(activity) = self.open_activity(&activity_path)? else {
            return Ok(true);
        };
        let _activity = match FileLock::try_exclusive(activity) {
            Ok(activity) => activity,
            Err(LockError::Held(_)) => return Ok(false),
            Err(LockError::Failed(error)) => return Err(error),
        };
        let Some(mut manifest) = self
            .load_from(&self.directory, id)?
            .filter(|manifest| manifest.rolling)
        else {
            return Ok(true);
        };
        let count = manifest.files.len();
        manifest
            .files
            .retain(|_, snapshot| snapshot.first.as_deref() == Some(id));
        if manifest.files.is_empty() {
            fs::remove_file(path)?;
            fs::remove_file(activity_path)?;
            File::open(root)?.sync_all()?;
        } else if manifest.files.len() != count {
            self.save(&path, &manifest, true)?;
        }
        Ok(true)
    }
}

fn is_referenced(root: &Path, expired: &str) -> io::Result<bool> {
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        let Some(id) = path.file_stem().and_then(|name| name.to_str()) else {
            continue;
        };
        if path
            .extension()
            .is_some_and(|extension| extension == "window")
            && window_path(root, id).is_ok()
            && let Some(window) = read_window(&path, id)?
            && window
                .checkpoints
                .iter()
                .any(|checkpoint| checkpoint == expired)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn window_path(root: &Path, id: &str) -> io::Result<PathBuf> {
    Ok(FileCheckpoints::location(root, id)?.with_extension("window"))
}

fn read_window(path: &Path, head: &str) -> io::Result<Option<Window>> {
    let invalid = || io::Error::new(ErrorKind::InvalidData, "invalid file checkpoint window");
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !private_regular(&metadata) || metadata.len() > ACTIVITY_BYTES {
        return Err(invalid());
    }
    let file = File::open(path)?;
    if !same_file(&file.metadata()?, &metadata) {
        return Err(invalid());
    }
    let window: Window = serde_json::from_reader(io::BufReader::new(file.take(ACTIVITY_BYTES + 1)))
        .map_err(|_| invalid())?;
    if window.copies == 0
        || window.checkpoints.len() > RETAINED_TURNS
        || !window.checkpoints.first().is_some_and(|id| id == head)
    {
        return Err(invalid());
    }
    Ok(Some(window))
}

fn write_window(
    directory: &File,
    root: &Path,
    path: &Path,
    window: &Window,
    replace: bool,
) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(file.as_file_mut(), window)?;
    file.as_file().sync_data()?;
    if replace {
        file.persist(path)?;
    } else {
        file.persist_noclobber(path)?;
    }
    directory.sync_all()
}

pub(super) fn remove_window(root: &Path, id: &str) -> io::Result<()> {
    let path = window_path(root, id)?;
    match fs::symlink_metadata(&path) {
        Ok(metadata) if private_regular(&metadata) => fs::remove_file(path),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}
