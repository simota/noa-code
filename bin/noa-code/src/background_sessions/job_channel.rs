use std::fs::{File, OpenOptions};
use std::io::{BufReader, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Instant;
use std::{fs, io};

use noa_code_core::file_lock::{FileLock, LockError, held_exclusively};
use serde_json::{Value, json};

use super::reply_delivery::{encode_frame, prompt_frame};
use super::{Job, POLL, RESOLVE_FILE_LINK, WORKER_STARTUP, idle, new_file, shell_job};
use crate::managed_sessions;

impl Job {
    pub(crate) fn run(&self, run: impl FnOnce() -> ExitCode) -> io::Result<ExitCode> {
        let mut lock = File::open(self.path("lock"))?;
        let worker = self.path("worker");
        let deadline = Instant::now() + WORKER_STARTUP;
        let lock = loop {
            match FileLock::try_exclusive(lock) {
                Ok(lock) => break lock,
                Err(LockError::Held(file))
                    if Instant::now() < deadline && !worker.try_exists()? =>
                {
                    std::thread::sleep(POLL);
                    lock = file;
                }
                Err(error) => return Err(error.into()),
            }
        };
        if worker.try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "This background run has already started.",
            ));
        }
        let starting = self.path("worker-starting");
        writeln!(new_file(&starting)?, "{}", std::process::id())?;
        fs::rename(starting, worker)?;
        let status = run();
        let state = if self.path("stop").is_file() {
            "stopped"
        } else if status != ExitCode::SUCCESS
            || idle::retired(self)? && self.last_result().is_some_and(|result| result.failed)
        {
            "failed"
        } else {
            "done"
        };
        writeln!(new_file(&self.path("exit"))?, "{state}")?;
        drop(lock);
        Ok(status)
    }

    pub(crate) fn run_shell(&self, script: &str) -> io::Result<ExitCode> {
        if !self.is_shell()? {
            return Err(io::Error::other("This job does not host a shell."));
        }
        self.run(|| match shell_job::run(self, script) {
            Ok(status) => status,
            Err(error) => {
                eprintln!("noa-code: background shell: {error}");
                ExitCode::FAILURE
            }
        })
    }

    pub(super) fn active(&self) -> io::Result<bool> {
        let lock = match File::open(self.path("lock")) {
            Ok(lock) => lock,
            Err(error) if error.kind() == io::ErrorKind::NotFound && self.run == self.directory => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        held_exclusively(&lock)
    }

    pub(super) fn send(&self, value: &Value) -> io::Result<()> {
        let data = encode_frame(value)?;
        let input = OpenOptions::new()
            .read(true)
            .append(true)
            .open(self.input_path())?;
        FileLock::exclusive(input)?.write_all(&data)
    }

    pub(super) fn request(&self, request: Value) -> io::Result<String> {
        if !self.active()? {
            return Err(io::Error::other("This session has stopped."));
        }
        let id = managed_sessions::random_session_id()?;
        self.send(&json!({"type":"control_request", "request_id":id, "request":request}))?;
        Ok(id)
    }

    pub(super) fn resolve_file_link(&self, path: &Path) -> io::Result<String> {
        self.request(json!({"subtype":RESOLVE_FILE_LINK, "path":path}))
    }

    pub(crate) fn send_prompt(&self, prompt: &str) -> io::Result<()> {
        self.send(&prompt_frame(prompt, None))
    }

    pub(super) fn output(&self) -> io::Result<BufReader<File>> {
        File::open(self.path("output")).map(BufReader::new)
    }

    pub(super) fn pending_approval(&self) -> io::Result<Option<(String, Value)>> {
        self.find_pending_approval(|_| true)
    }

    pub(super) fn find_pending_approval(
        &self,
        matches: impl Fn(&str) -> bool,
    ) -> io::Result<Option<(String, Value)>> {
        for entry in fs::read_dir(&self.run)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|name| name.strip_prefix("approval-"))
                .filter(|id| matches(id))
            {
                match File::open(entry.path()) {
                    Ok(file) => return Ok(Some((id.to_owned(), serde_json::from_reader(file)?))),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(None)
    }

    pub(super) fn answer(&self, id: &str, response: Value) -> io::Result<()> {
        self.send(&json!({
            "type":"control_response",
            "response":{"subtype":"success","request_id":id,"response":response},
        }))
    }
}
