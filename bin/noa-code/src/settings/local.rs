use std::ffi::OsStr;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use noa_code_core::file_lock::{FileLock, INHERITED_LOCK_GRACE};
use noa_code_core::read_path::open_canonical_regular_file;
use serde_json::{Map, Value};

use crate::{managed_sessions, sessions};

use super::{MAX_BYTES, object, read_file};

pub const FILE: &str = ".claude/settings.local.json";

#[derive(Clone)]
pub struct LocalSettings {
    pub root: PathBuf,
    state: Option<PathBuf>,
}

impl LocalSettings {
    pub fn for_workspace(cwd: &Path) -> Self {
        Self {
            root: repository_settings_root(cwd).unwrap_or_else(|| cwd.to_owned()),
            state: managed_sessions::state_directory()
                .ok()
                .map(|state| state.join("local-permissions")),
        }
    }

    pub fn approved_directories(&self, settings: &Map<String, Value>) -> io::Result<Vec<Value>> {
        let Some(directories) = settings
            .get("permissions")
            .and_then(|permissions| permissions.get("additionalDirectories"))
            .and_then(Value::as_array)
        else {
            return Ok(Vec::new());
        };
        let Some(state) = self.state.as_deref() else {
            return Ok(Vec::new());
        };
        let Some(state) = private_directory(state)? else {
            return Ok(Vec::new());
        };
        let approvals = read_object(&state.join("directories.json"), &state)?;
        let path = self.root.join(FILE);
        let Some(approved) = path
            .to_str()
            .and_then(|key| approvals.get(key))
            .and_then(Value::as_array)
        else {
            return Ok(Vec::new());
        };
        self.check_personal_file()?;
        Ok(directories
            .iter()
            .filter(|value| approved.contains(value))
            .cloned()
            .collect())
    }

    pub fn external_imports_allowed(&self) -> io::Result<Option<bool>> {
        let Some(state) = self
            .state
            .as_deref()
            .map(private_directory)
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        let approvals = read_object(&state.join("instruction-imports.json"), &state)?;
        Ok(self
            .root
            .to_str()
            .and_then(|key| approvals.get(key))
            .and_then(Value::as_bool))
    }

    pub fn remember_external_imports(&self, approved: bool) -> io::Result<bool> {
        let state = self
            .state
            .as_deref()
            .ok_or_else(|| io::Error::other("no user state directory"))?;
        let key = self
            .root
            .to_str()
            .ok_or_else(|| io::Error::other("project path is not UTF-8"))?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(state)?;
        let state = private_directory(state)?
            .ok_or_else(|| io::Error::other("permission state is not private"))?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(state.join("instruction-imports.lock"))?;
        let _lock = FileLock::exclusive_within(lock, INHERITED_LOCK_GRACE)?;
        let path = state.join("instruction-imports.json");
        let mut approvals = read_object(&path, &state)?;
        if let Some(existing) = approvals.get(key).and_then(Value::as_bool) {
            return Ok(existing);
        }
        approvals.insert(key.to_owned(), Value::Bool(approved));
        replace_object(&path, &approvals)?;
        Ok(approved)
    }

    pub fn remember(&self, directory: &Path) -> io::Result<PathBuf> {
        let path = self.root.join(FILE);
        let key = path
            .to_str()
            .ok_or_else(|| io::Error::other("local settings path is not UTF-8"))?;
        let directory = directory
            .to_str()
            .ok_or_else(|| io::Error::other("directory path is not UTF-8"))?;
        let state = self
            .state
            .as_deref()
            .ok_or_else(|| io::Error::other("no user state directory"))?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(state)?;
        let state = private_directory(state)?
            .ok_or_else(|| io::Error::other("permission state is not private"))?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(state.join("directories.lock"))?;
        let _lock = FileLock::exclusive_within(lock, INHERITED_LOCK_GRACE)?;

        self.check_personal_file()?;
        let approval_path = state.join("directories.json");
        let mut approvals = read_object(&approval_path, &state)?;
        let settings_file = SettingsFile::open(
            path.parent().expect("local settings directory"),
            "settings.local.json",
            true,
        )?;
        let mut settings = settings_file.object.clone();
        let permissions = settings
            .entry("permissions")
            .or_insert_with(|| Value::Object(Map::new()));
        let permissions = permissions
            .as_object_mut()
            .ok_or_else(|| io::Error::other("expected a permissions object"))?;
        let saved = append_directory(permissions, "additionalDirectories", directory)?;
        let approved = append_directory(&mut approvals, key, directory)?;
        if saved {
            settings_file.save(&settings)?;
        }
        if approved {
            replace_object(&approval_path, &approvals)?;
        }
        Ok(path)
    }

    pub(crate) fn check_personal_file(&self) -> io::Result<()> {
        let path = self.root.join(FILE);
        Self::check_personal_path(&self.root, &path)
    }

    pub(super) fn check_personal_path(root: &Path, path: &Path) -> io::Result<()> {
        Self::check_owned_settings_path(path)?;
        if repository_worktree(root).is_some() {
            let output = git(
                root,
                &["ls-files", "--cached", "--", ".claude/settings.local.json"],
            )?;
            if !output.status.success() {
                return Err(io::Error::other(
                    "cannot determine whether local settings are tracked",
                ));
            }
            if !output.stdout.is_empty() {
                return Err(io::Error::other("local settings are tracked by Git"));
            }
        }
        Ok(())
    }

    pub(super) fn check_owned_settings_path(path: &Path) -> io::Result<()> {
        let parent = path.parent().expect("local settings directory");
        for (entry, is_directory) in [(parent, true), (path, false)] {
            match fs::symlink_metadata(entry) {
                Ok(meta)
                    if owned(&meta)
                        && if is_directory {
                            meta.is_dir()
                        } else {
                            meta.is_file()
                        } => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
                Ok(_) => {
                    return Err(io::Error::other(
                        "local settings must be a personal file without symlinks",
                    ));
                }
            }
        }
        Ok(())
    }
}

pub(super) fn repository_settings_root(cwd: &Path) -> Option<PathBuf> {
    let worktree = repository_worktree(cwd)?;
    let output = git(cwd, &["worktree", "list", "--porcelain", "-z"]).ok()?;
    if !output.status.success() {
        return None;
    }
    let mut paths = output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|record| record.strip_prefix(b"worktree "))
        .map(|bytes| Path::new(OsStr::from_bytes(bytes)));
    let root = paths.next()?.canonicalize().ok()?;
    if root != worktree && !paths.any(|path| path == worktree) {
        return None;
    }
    if std::env::home_dir()
        .and_then(|home| home.canonicalize().ok())
        .as_deref()
        == Some(&root)
        || !root.metadata().is_ok_and(|meta| owned(&meta))
        || !root
            .join(".git")
            .symlink_metadata()
            .is_ok_and(|meta| !meta.is_symlink() && owned(&meta))
        || root
            .join(".claude")
            .symlink_metadata()
            .is_ok_and(|meta| !owned(&meta))
    {
        return None;
    }
    Some(root)
}

pub(crate) fn repository_worktree(cwd: &Path) -> Option<&Path> {
    cwd.ancestors().find(|directory| {
        let marker = directory.join(".git");
        match marker.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                !matches!(marker.join("HEAD").symlink_metadata(), Err(error) if error.kind() == ErrorKind::NotFound)
            }
            Ok(_) => true,
            Err(error) => error.kind() != ErrorKind::NotFound,
        }
    })
}

fn git(cwd: &Path, args: &[&str]) -> io::Result<Output> {
    Command::new("git")
        .current_dir(cwd)
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
        .args(args)
        .stderr(Stdio::null())
        .output()
}

pub(crate) fn effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

pub(super) fn owned(metadata: &fs::Metadata) -> bool {
    metadata.uid() == effective_uid()
}

pub(crate) fn private_directory(path: &Path) -> io::Result<Option<PathBuf>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && owned(&meta) && meta.mode() & 0o077 == 0 => {
            path.canonicalize().map(Some)
        }
        Ok(_) => Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn update_settings_file<T>(
    dir: &Path,
    file: &str,
    update: impl FnOnce(&mut Map<String, Value>) -> io::Result<T>,
) -> io::Result<T> {
    update_settings_file_with_lock_wait(dir, file, INHERITED_LOCK_GRACE, update)
}

pub(crate) fn update_settings_file_with_lock_wait<T>(
    dir: &Path,
    file: &str,
    lock_wait: std::time::Duration,
    update: impl FnOnce(&mut Map<String, Value>) -> io::Result<T>,
) -> io::Result<T> {
    let file = SettingsFile::open_with_lock_wait(dir, file, false, lock_wait)?;
    let mut object = file.object.clone();
    let result = update(&mut object)?;
    file.save(&object)?;
    Ok(result)
}

pub(crate) fn save_status_line(
    dir: &Path,
    reviewed: Option<&Value>,
    script: Option<&str>,
) -> io::Result<Option<PathBuf>> {
    let file = SettingsFile::open(dir, "settings.json", false)?;
    if file.object.get("statusLine") != reviewed {
        return Err(io::Error::other(
            "statusLine changed while the proposal was being reviewed",
        ));
    }
    let mut object = file.object.clone();
    let Some(script) = script else {
        object.remove("statusLine");
        file.save(&object)?;
        return Ok(None);
    };
    let path = file.path.with_file_name(format!(
        "statusline-{}.sh",
        managed_sessions::random_session_id()?
    ));
    let path_text = path
        .to_str()
        .ok_or_else(|| io::Error::other("status line script path must be UTF-8"))?;
    let command = format!("/bin/sh '{}'", path_text.replace('\'', "'\\''"));
    let mut status = reviewed
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    status.insert("type".into(), Value::String("command".into()));
    status.insert("command".into(), Value::String(command));
    object.insert("statusLine".into(), Value::Object(status));
    if let Err(error) = sessions::write_private(&path, script) {
        if error.kind() != ErrorKind::AlreadyExists {
            let _ = fs::remove_file(&path);
        }
        return Err(error);
    }
    if let Err(error) = file.save(&object) {
        let _ = fs::remove_file(&path);
        return Err(error);
    }
    Ok(Some(path))
}

pub(crate) fn read_project_object(dir: &Path, file: &str) -> io::Result<Map<String, Value>> {
    match dir.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() && owned(&metadata) && dir.canonicalize()? == dir => {
            read_object(&dir.join(file), dir)
        }
        Ok(_) => Err(io::Error::other(
            "workspace settings directory must be owned by the user and must not be a symlink",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error),
    }
}

pub(crate) fn update_project_object<T>(
    dir: &Path,
    name: &str,
    update: impl FnOnce(&mut Map<String, Value>) -> io::Result<T>,
) -> io::Result<T> {
    let file = SettingsFile::open(dir, name, true)?;
    let mut object = file.object.clone();
    let result = update(&mut object)?;
    if object != file.object {
        file.save(&object)?;
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(result)
}

pub(crate) fn lock_personal_file(path: &Path) -> io::Result<FileLock> {
    lock_personal_file_for(path, INHERITED_LOCK_GRACE)
}

pub(crate) fn lock_personal_file_for(
    path: &Path,
    wait: std::time::Duration,
) -> io::Result<FileLock> {
    let directory = path.parent().expect("lock file directory").metadata()?;
    if !directory.is_dir() || !owned(&directory) {
        return Err(io::Error::other("lock directory must be owned by the user"));
    }
    if path
        .symlink_metadata()
        .is_ok_and(|meta| !meta.is_file() || !owned(&meta))
    {
        return Err(io::Error::other("settings lock must be a personal file"));
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)?;
    Ok(FileLock::exclusive_within(lock, wait)?)
}

pub(super) struct SettingsFile {
    _lock: FileLock,
    path: PathBuf,
    directory: (u64, u64),
    pub object: Map<String, Value>,
}

impl SettingsFile {
    pub fn open(dir: &Path, file: &str, workspace: bool) -> io::Result<Self> {
        Self::open_with_lock_wait(dir, file, workspace, INHERITED_LOCK_GRACE)
    }

    pub fn open_with_lock_wait(
        dir: &Path,
        file: &str,
        workspace: bool,
        lock_wait: std::time::Duration,
    ) -> io::Result<Self> {
        if workspace && dir.symlink_metadata().is_ok_and(|meta| meta.is_symlink()) {
            return Err(io::Error::other(
                "workspace settings directory must not be a symlink",
            ));
        }
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        let mut file = Self::lock_for(dir, file, workspace, lock_wait)?;
        file.object = read_object(&file.path, file.path.parent().expect("settings directory"))?;
        Ok(file)
    }

    fn lock(dir: &Path, file: &str, workspace: bool) -> io::Result<Self> {
        Self::lock_for(dir, file, workspace, INHERITED_LOCK_GRACE)
    }

    fn lock_for(
        dir: &Path,
        file: &str,
        workspace: bool,
        lock_wait: std::time::Duration,
    ) -> io::Result<Self> {
        let resolved = dir.canonicalize()?;
        if workspace && resolved != dir {
            return Err(io::Error::other("workspace settings directory changed"));
        }
        let metadata = resolved.metadata()?;
        if !metadata.is_dir() || !owned(&metadata) {
            return Err(io::Error::other(
                "settings directory must be owned by the user",
            ));
        }
        let lock = lock_personal_file_for(&resolved.join(".noa-code-settings.lock"), lock_wait)?;
        Ok(Self {
            _lock: lock,
            path: resolved.join(file),
            directory: (metadata.dev(), metadata.ino()),
            object: Map::new(),
        })
    }

    fn unchanged_directory(&self, directory: &Path) -> io::Result<bool> {
        let metadata = directory.symlink_metadata()?;
        Ok(metadata.is_dir() && self.directory == (metadata.dev(), metadata.ino()))
    }

    pub fn save(&self, object: &Map<String, Value>) -> io::Result<()> {
        if self.object != *object {
            let directory = self.path.parent().expect("settings directory");
            if !self.unchanged_directory(directory)?
                || read_object(&self.path, directory)? != self.object
            {
                return Err(io::Error::other("settings changed during update"));
            }
            replace_object(&self.path, object)?;
        }
        Ok(())
    }
}

pub(crate) fn repair_settings_syntax(
    path: &Path,
    expected: &str,
    replacement: &str,
) -> io::Result<()> {
    let directory = path.parent().expect("settings directory");
    let name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .expect("settings filename");
    let file = SettingsFile::lock(directory, name, true)?;
    if !file.unchanged_directory(directory)?
        || read_personal_file(&file.path, directory)?.as_deref() != Some(expected.as_bytes())
    {
        return Err(io::Error::other(
            "settings changed after the repair was proposed",
        ));
    }
    replace_file_contents(&file.path, replacement)?;
    fs::File::open(directory)?.sync_all()
}

pub(crate) fn repair_instruction_file(
    path: &Path,
    expected: &str,
    replacement: &str,
    check_references: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let directory = path.parent().expect("instruction directory");
    let file = open_canonical_regular_file(path)?;
    let metadata = file.metadata()?;
    if !owned(&metadata) {
        return Err(io::Error::other("expected a personal instruction file"));
    }
    let mut file = FileLock::exclusive_within(file, INHERITED_LOCK_GRACE)?;
    replace_file_contents_with(path, replacement, |temp| {
        fs::set_permissions(temp, metadata.permissions())?;
        fs::File::open(temp)?.sync_all()?;
        check_references()?;
        let mut contents = Vec::new();
        (&mut *file)
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut contents)?;
        let current = path.symlink_metadata()?;
        if !current.is_file()
            || (current.dev(), current.ino(), current.mode(), current.uid())
                != (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.mode(),
                    metadata.uid(),
                )
            || contents != expected.as_bytes()
        {
            return Err(io::Error::other(
                "instruction file changed after the repair was proposed",
            ));
        }
        Ok(())
    })?;
    fs::File::open(directory)?.sync_all()
}

pub(crate) fn read_personal_file(path: &Path, root: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && owned(&meta) => {}
        Ok(_) => {
            return Err(io::Error::other(
                "expected a personal file without symlinks",
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    read_file(path, Some(root)).map(Some)
}

pub(crate) fn read_object(path: &Path, root: &Path) -> io::Result<Map<String, Value>> {
    match read_personal_file(path, root)? {
        Some(bytes) => object(&bytes).ok_or_else(|| io::Error::other("invalid settings JSON")),
        None => Ok(Map::new()),
    }
}

fn append_directory(
    object: &mut Map<String, Value>,
    key: &str,
    directory: &str,
) -> io::Result<bool> {
    let list = object
        .entry(key)
        .or_insert_with(|| Value::Array(Vec::new()));
    let list = list
        .as_array_mut()
        .ok_or_else(|| io::Error::other("expected an additional directories array"))?;
    let directory = Value::String(directory.to_owned());
    if list.contains(&directory) {
        return Ok(false);
    }
    list.push(directory);
    Ok(true)
}

pub(crate) fn replace_object(path: &Path, object: &Map<String, Value>) -> io::Result<()> {
    let text = serde_json::to_string_pretty(object)?;
    if text.len() >= MAX_BYTES {
        return Err(io::Error::other("settings exceed 2 MiB"));
    }
    replace_json_file(path, text)
}

pub(crate) fn replace_json_array(path: &Path, entries: &[Value]) -> io::Result<()> {
    let text = serde_json::to_string(entries)?;
    if text.len() >= MAX_BYTES {
        return Err(io::Error::new(
            ErrorKind::FileTooLarge,
            "inbox exceeds 2 MiB",
        ));
    }
    replace_json_file(path, text)
}

fn replace_json_file(path: &Path, mut text: String) -> io::Result<()> {
    text.push('\n');
    replace_file_contents(path, &text)
}

pub(crate) fn replace_file_contents(path: &Path, text: &str) -> io::Result<()> {
    replace_file_contents_with(path, text, |_| Ok(()))
}

fn replace_file_contents_with(
    path: &Path,
    text: &str,
    prepare: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let temp = path.with_file_name(format!(
        ".settings-{}.tmp",
        managed_sessions::random_session_id()?
    ));
    let result = sessions::write_private(&temp, text).and_then(|()| {
        prepare(&temp)?;
        fs::rename(&temp, path)
    });
    if result
        .as_ref()
        .is_err_and(|error| error.kind() != ErrorKind::AlreadyExists)
    {
        let _ = fs::remove_file(temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Workspace(PathBuf);

    #[test]
    fn external_instruction_decisions_are_private_and_independent_per_project() {
        let workspace = Workspace::new();
        let settings = workspace.local_settings();
        assert_eq!(settings.external_imports_allowed().unwrap(), None);
        assert!(!settings.remember_external_imports(false).unwrap());
        assert!(!settings.remember_external_imports(true).unwrap());
        let other = LocalSettings {
            root: workspace.0.join("other"),
            state: settings.state.clone(),
        };
        assert_eq!(other.external_imports_allowed().unwrap(), None);
        assert!(other.remember_external_imports(true).unwrap());
        assert_eq!(settings.external_imports_allowed().unwrap(), Some(false));
        assert_eq!(other.external_imports_allowed().unwrap(), Some(true));
        let state = settings.state.unwrap();
        assert_eq!(fs::metadata(&state).unwrap().mode() & 0o077, 0);
        assert_eq!(
            fs::metadata(state.join("instruction-imports.json"))
                .unwrap()
                .mode()
                & 0o077,
            0
        );
    }

    impl Workspace {
        fn new() -> Self {
            let path = std::env::temp_dir().join(managed_sessions::random_session_id().unwrap());
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }

        fn local_settings(&self) -> LocalSettings {
            let root = self.0.join("work");
            fs::create_dir_all(root.join(".claude")).unwrap();
            LocalSettings {
                root,
                state: Some(self.0.join("state")),
            }
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn plans_directory_is_relative_to_the_checkout_root() {
        let checkout = Workspace::new();
        let root = checkout.0.clone();
        let nested = root.join("src/module");
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join(".git"), "gitdir: /fixture").unwrap();
        let settings = super::super::Settings {
            layers: vec![
                json!({"plansDirectory":"./docs/../plans"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            ..Default::default()
        };
        assert_eq!(
            settings.plans_directory(&nested),
            Some((root, "plans".into()))
        );
    }

    #[test]
    fn remembers_only_the_approved_directory_and_preserves_other_settings() {
        let workspace = Workspace::new();
        fs::create_dir(workspace.0.join(".git")).unwrap();
        let local = workspace.local_settings();
        let path = local.root.join(FILE);
        let approved = workspace.0.join("approved");
        let unapproved = workspace.0.join("unapproved");
        fs::create_dir(&approved).unwrap();
        fs::create_dir(&unapproved).unwrap();
        fs::write(
            &path,
            json!({
                "permissions": {
                    "deny": ["Read(private.txt)"],
                    "additionalDirectories": [&unapproved]
                },
                "theme": "dark"
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(local.remember(&approved).unwrap(), path);
        assert_eq!(local.remember(&approved).unwrap(), path);
        let saved = read_object(&path, &local.root).unwrap();
        assert_eq!(
            Value::Object(saved.clone()),
            json!({
                "permissions": {
                    "deny": ["Read(private.txt)"],
                    "additionalDirectories": [&unapproved, &approved]
                },
                "theme": "dark"
            })
        );
        assert_eq!(
            local.approved_directories(&saved).unwrap(),
            vec![json!(approved)]
        );
    }

    #[test]
    fn refuses_to_overwrite_invalid_or_linked_local_settings() {
        let workspace = Workspace::new();
        let local = workspace.local_settings();
        let path = local.root.join(FILE);
        let malformed = b"{ incomplete";
        fs::write(&path, malformed).unwrap();
        assert!(local.remember(&workspace.0).is_err());
        assert_eq!(fs::read(&path).unwrap(), malformed);
        let target = workspace.0.join("linked.json");
        fs::rename(&path, &target).unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(local.remember(&workspace.0).is_err());
        assert_eq!(fs::read_link(&path).unwrap(), target);
        assert_eq!(fs::read(&path).unwrap(), malformed);
    }
}
#[test]
fn settings_writer_releases_the_lock_with_an_inherited_descriptor() {
    let directory = noa_code_tools::tempdir().unwrap();
    let writer = SettingsFile::open(directory.path(), "settings.json", false).unwrap();
    let inherited = writer._lock.try_clone().unwrap();
    drop(writer);

    let next = SettingsFile::open(directory.path(), "settings.json", false);
    assert!(next.is_ok(), "the closed writer still holds the lock");
    drop(inherited);
}

#[test]
fn a_released_personal_lock_is_free_while_a_forked_child_still_holds_it() {
    let directory = noa_code_tools::tempdir().unwrap();
    let path = directory.path().join("fixture.lock");
    let lock = lock_personal_file(&path).unwrap();
    let child = crate::forked_child::ForkedChild::holding_descriptors();
    drop(lock);
    let relocked = lock_personal_file(&path);
    assert!(child.release().unwrap().success());
    relocked.unwrap();
}
