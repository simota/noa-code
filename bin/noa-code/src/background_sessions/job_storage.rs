use std::fs::{DirBuilder, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use std::{fs, io};

use noa_code_agent::Session;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};

use super::attach::Frames;
use super::input_records::write_name;
use super::record_cache::{SESSION_NAMES, cached_record};
use super::transcripts::{managed_transcript_from, saved_session};
use super::{
    Job, POLL, RENAME_SESSION, SHELL_RETENTION, idle, new_file, open_private_job_file, root,
};
use crate::{managed_sessions, settings, tui};

impl Job {
    pub(super) fn create(cwd: &Path, name: Option<&str>, id: &str) -> io::Result<Self> {
        Self::create_with_transcript(cwd, name, id, None)
    }

    pub(super) fn create_with_transcript(
        cwd: &Path,
        name: Option<&str>,
        id: &str,
        transcript: Option<&Path>,
    ) -> io::Result<Self> {
        Self::create_with_metadata(cwd, name, id, transcript, "background")
    }

    pub(super) fn create_with_metadata(
        cwd: &Path,
        name: Option<&str>,
        id: &str,
        transcript: Option<&Path>,
        kind: &str,
    ) -> io::Result<Self> {
        let directory = root()?.join(id);
        DirBuilder::new().mode(0o700).create(&directory)?;
        DirBuilder::new()
            .mode(0o700)
            .create(directory.join("tmp"))?;
        serde_json::to_writer(
            new_file(&directory.join("job.json"))?,
            &json!({
                "id": &id[..8], "sessionId":id, "kind":kind, "cwd":cwd, "name":name,
                "transcript":transcript,
                "startedAt":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis(),
            }),
        )?;
        Ok(Self {
            run: directory.clone(),
            directory,
        })
    }

    pub(super) fn metadata(&self) -> io::Result<Value> {
        serde_json::from_reader(File::open(self.directory.join("job.json"))?)
            .map_err(io::Error::from)
    }

    pub(crate) fn provisional_name(&self) -> io::Result<Option<String>> {
        match File::open(self.directory.join("name.json")) {
            Ok(file) => serde_json::from_reader(file)
                .map(Some)
                .map_err(io::Error::from),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) fn display_name(&self, metadata: &Value) -> io::Result<Option<String>> {
        let recorded = self
            .transcript_from(metadata)
            .ok()
            .flatten()
            .and_then(|path| {
                cached_record(path, &SESSION_NAMES, Session::read_name_or_title)
                    .ok()
                    .flatten()
            });
        match recorded {
            Some(name) => Ok(Some(name)),
            None => Ok(self
                .provisional_name()?
                .or_else(|| metadata["name"].as_str().map(str::to_owned))),
        }
    }

    pub(super) fn rename(&self, name: &str) -> io::Result<()> {
        if self.is_shell()? {
            return write_name(&self.directory, name);
        }
        idle::settle(self)?;
        if !self.active()? {
            return match self.transcript()? {
                Some(path) => noa_code_agent::SessionResume::open(&path)?.rename(name),
                None => write_name(&self.directory, name),
            };
        }
        let id = managed_sessions::random_session_id()?;
        let mut output = File::open(self.path("output"))?;
        output.seek(SeekFrom::End(0))?;
        let mut frames = Frames::new(output);
        self.send(&json!({
            "type":"control_request", "request_id":id,
            "request":{"subtype":RENAME_SESSION,"name":name},
        }))?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            while let Some(frame) = frames.next()? {
                let response = &frame["response"];
                if frame["type"] == "control_response" && response["request_id"] == id {
                    return if response["subtype"] == "success" {
                        Ok(())
                    } else {
                        Err(io::Error::other(
                            response["error"]
                                .as_str()
                                .unwrap_or("Cannot rename session."),
                        ))
                    };
                }
            }
            if !self.active()? {
                return Err(io::Error::other(
                    "The background session stopped during the rename.",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The background session has not confirmed the rename.",
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    pub(super) fn is_shell(&self) -> io::Result<bool> {
        Ok(self.metadata()?["kind"] == "shell")
    }

    pub(super) fn expire_shell(&self) -> bool {
        if !fs::metadata(self.path("exit"))
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age >= SHELL_RETENTION)
        {
            return false;
        }
        let Ok(guard) = File::open(&self.directory) else {
            return false;
        };
        let Ok(guard) = FileLock::try_exclusive(guard) else {
            return false;
        };
        let _attachment = match File::open(self.path("attachment")) {
            Ok(file) => match FileLock::try_exclusive(file) {
                Ok(attachment) => Some(attachment),
                Err(_) => return false,
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return false,
        };
        guard
            .metadata()
            .ok()
            .zip(self.directory.symlink_metadata().ok())
            .is_some_and(|(opened, current)| {
                opened.dev() == current.dev() && opened.ino() == current.ino()
            })
            && fs::remove_dir_all(&self.directory).is_ok()
    }

    pub(super) fn directory(id: &str) -> io::Result<PathBuf> {
        Self::directory_in(&root()?, id)
    }

    pub(super) fn directory_in(root: &Path, id: &str) -> io::Result<PathBuf> {
        let id = managed_sessions::parse_session_id(id).map_err(io::Error::other)?;
        let path = root.join(id);
        settings::private_directory(&path)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No background session."))
    }

    pub(super) fn open(id: &str) -> io::Result<Self> {
        Self::open_directory(Self::directory(id)?)
    }

    pub(super) fn open_directory(directory: PathBuf) -> io::Result<Self> {
        let run = match fs::read_to_string(directory.join("current")) {
            Ok(run) => Self::run_directory(&directory, &run)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => directory.clone(),
            Err(error) => return Err(error),
        };
        Ok(Self { directory, run })
    }

    pub(crate) fn open_run(id: &str, run: &str) -> io::Result<Self> {
        let directory = Self::directory(id)?;
        let run = Self::run_directory(&directory, run)?;
        Ok(Self { directory, run })
    }

    pub(super) fn run_directory(directory: &Path, run: &str) -> io::Result<PathBuf> {
        let run = managed_sessions::parse_session_id(run).map_err(io::Error::other)?;
        let path = directory.join(format!("run-{run}"));
        settings::private_directory(&path)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Missing private background run.")
        })
    }

    pub(crate) fn id(&self) -> &str {
        self.directory
            .file_name()
            .and_then(|name| name.to_str())
            .expect("background session UUID")
    }

    pub(super) fn short_id(&self) -> &str {
        &self.id()[..8]
    }

    pub(super) fn operation(&self) -> io::Result<FileLock> {
        let operation = FileLock::exclusive(File::open(&self.directory)?)?;
        self.check_operation(&operation)?;
        Ok(operation)
    }

    pub(super) fn check_operation(&self, directory: &File) -> io::Result<(u64, u64)> {
        let opened = directory.metadata()?;
        let current = self.directory.symlink_metadata()?;
        if opened.dev() != current.dev() || opened.ino() != current.ino() {
            return Err(io::Error::other("The background session was replaced."));
        }
        Ok((opened.dev(), opened.ino()))
    }

    pub(super) fn path(&self, file: &str) -> PathBuf {
        self.run.join(file)
    }

    pub(crate) fn input_path(&self) -> PathBuf {
        self.path("input")
    }

    pub(crate) fn restore_clipboard(
        &self,
        source: &noa_code_agent::RecalledClipboard,
    ) -> io::Result<tui::QueuedDraft> {
        let run = if let Some(run) = &source.run {
            Self::run_directory(&self.directory, run)?
        } else {
            self.directory.clone()
        };
        let input = open_private_job_file(&run.join("input"), &run)?;
        crate::print_input::read_clipboard_at(&input, source.offset, source.length)
    }

    pub(crate) fn cwd(&self) -> io::Result<PathBuf> {
        let metadata: Value =
            serde_json::from_reader(File::open(self.directory.join("job.json"))?)?;
        metadata["cwd"]
            .as_str()
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("Background session has no working directory."))
    }

    pub(crate) fn effective_cwd(&self) -> io::Result<PathBuf> {
        if let Some(saved) = saved_session(self.id())? {
            return Ok(saved.config.cwd);
        }
        self.recorded_cwd()
    }

    pub(super) fn recorded_cwd(&self) -> io::Result<PathBuf> {
        match fs::read(self.directory.join("working-directory.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::from),
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.cwd(),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn transcript(&self) -> io::Result<Option<PathBuf>> {
        self.transcript_from(&self.metadata()?)
    }

    pub(crate) fn save_stash(&self, stash: &tui::StashRecord) -> io::Result<()> {
        let mut serialized = serde_json::to_string(&stash.object())?;
        serialized.push('\n');
        if serialized.len() > tui::StashRecord::MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "The stashed draft exceeds 10 MiB.",
            ));
        }
        let _operation = self.operation()?;
        settings::replace_file_contents(&self.directory.join("prompt-stash.json"), &serialized)
    }

    pub(crate) fn take_stash(&self) -> io::Result<Option<tui::StashRecord>> {
        let _operation = self.operation()?;
        let path = self.directory.join("prompt-stash.json");
        match path.symlink_metadata() {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let file = open_private_job_file(&path, &self.directory)?;
        let mut bytes = Vec::new();
        file.take((tui::StashRecord::MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > tui::StashRecord::MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "The stashed draft exceeds 10 MiB.",
            ));
        }
        let record = tui::StashRecord::read(&bytes)?;
        fs::remove_file(path)?;
        Ok(Some(record))
    }

    fn transcript_from(&self, metadata: &Value) -> io::Result<Option<PathBuf>> {
        if metadata["kind"] == "shell" {
            return Ok(None);
        }
        if let Some(path) = metadata["transcript"].as_str().map(PathBuf::from) {
            if !path.is_absolute() {
                return Err(io::Error::other("The background transcript path changed."));
            }
            let actual = path.canonicalize().map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    io::Error::new(
                        error.kind(),
                        "This session's saved conversation is no longer on disk.",
                    )
                } else {
                    error
                }
            })?;
            if actual != path {
                return Err(io::Error::other("The background transcript path changed."));
            }
            Ok(Some(path))
        } else {
            let state = self
                .directory
                .parent()
                .and_then(Path::parent)
                .expect("background job state directory");
            managed_transcript_from(
                &managed_sessions::Store::from_state_directory(state),
                self.id(),
            )
        }
    }
}
