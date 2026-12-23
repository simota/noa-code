use std::ffi::OsStr;
use std::fs::{DirBuilder, File};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use std::{fs, io};

use noa_code_core::file_lock::{FileLock, LockError, held_exclusively};
use serde_json::{Map, Value, json};

use super::super::{Job, managed_sessions, settings};
use super::control::{generation, unresponsive};
use super::locks::{lock_held, open_lock, remove, stable_hash};
use super::logs::open_log;
use super::{POLL, RESPONSE_TIMEOUT, START_TIMEOUT, gateway};

pub(super) struct Instance {
    pub(super) directory: PathBuf,
    pub(super) config: PathBuf,
    pub(super) configuration_file: Option<PathBuf>,
    pub(super) log_file: Option<PathBuf>,
    pub(super) foreground: bool,
}

impl Instance {
    pub(super) fn locate() -> io::Result<Self> {
        let config = crate::claude_config_dir()
            .ok_or_else(|| io::Error::other("No Claude configuration directory."))?;
        let config = std::path::absolute(config)?;
        let config = config.canonicalize().unwrap_or(config);
        let hash = stable_hash(config.as_os_str().as_bytes());
        let directory = managed_sessions::state_directory()?
            .join("background-daemon")
            .join(format!("{hash:016x}"));
        Ok(Self {
            directory,
            config,
            configuration_file: None,
            log_file: None,
            foreground: false,
        })
    }

    pub(super) fn prepare(&self) -> io::Result<()> {
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&self.directory)?;
        settings::private_directory(&self.directory)?
            .ok_or_else(|| io::Error::other("The supervisor requires a private directory."))?;
        for subdirectory in ["clients", "workers"] {
            let directory = self.path(subdirectory);
            DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&directory)?;
            settings::private_directory(&directory)?
                .ok_or_else(|| io::Error::other("The supervisor requires a private directory."))?;
        }
        Ok(())
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }

    pub(super) fn gate(&self) -> io::Result<FileLock> {
        FileLock::exclusive(open_lock(&self.path("operations"))?)
    }

    pub(super) fn try_gate(&self) -> Result<FileLock, LockError> {
        FileLock::try_exclusive(open_lock(&self.path("operations")).map_err(LockError::Failed)?)
    }

    pub(super) fn running(&self) -> io::Result<bool> {
        lock_held(&self.path("lease"))
    }

    pub(super) fn record(&self) -> io::Result<Map<String, Value>> {
        settings::read_object(&self.path("state.json"), &self.directory)
    }

    pub(super) fn log(&self) -> io::Result<File> {
        open_log(&self.log_path(), true)
    }

    pub(super) fn log_path(&self) -> PathBuf {
        self.log_file
            .clone()
            .unwrap_or_else(|| self.path("daemon.log"))
    }

    pub(super) fn probe(
        &self,
        state: &Map<String, Value>,
        endpoint: Option<&OsStr>,
    ) -> io::Result<Option<bool>> {
        if state.get("probe") != Some(&Value::Bool(true)) {
            return Ok(self.running()?.then_some(false));
        }
        let nonce = managed_sessions::random_session_id()?;
        let generation = generation(state)?;
        let mut transfer = endpoint
            .filter(|_| state.get("gatewayProbe") == Some(&Value::Bool(true)))
            .map(|endpoint| gateway::Transfer::new(self, &nonce, endpoint))
            .transpose()?;
        let mut probe = json!({"generation":generation, "nonce":nonce});
        if transfer.is_some() {
            probe["checkGateway"] = json!(true);
        }
        let probe = probe.as_object().expect("supervisor probe");
        settings::replace_object(&self.path("probe.json"), probe)?;
        let deadline = Instant::now() + RESPONSE_TIMEOUT;
        while self.running()? {
            let reply = settings::read_object(&self.path("probe-reply.json"), &self.directory)?;
            if reply.get("nonce").and_then(Value::as_str) == Some(nonce.as_str())
                && reply.get("generation").and_then(Value::as_str) == Some(generation)
            {
                return Ok(Some(
                    reply.get("gatewayMatches") == Some(&Value::Bool(true)),
                ));
            }
            if Instant::now() >= deadline {
                break;
            }
            if let Some(transfer) = &mut transfer {
                transfer.send()?;
            }
            std::thread::sleep(POLL);
        }
        Ok(None)
    }

    pub(super) fn ensure(&self, endpoint: Option<&OsStr>) -> io::Result<bool> {
        if self.running()? {
            if let Some(matches) = self.probe(&self.record()?, endpoint)? {
                return Ok(matches);
            }
            if self.running()? {
                return Err(unresponsive());
            }
        }
        let id = managed_sessions::random_session_id()?;
        let state = managed_sessions::state_directory()?;
        let state_home = state.parent().expect("application state directory");
        let log = self.log()?;
        let mut service = crate::process_wrapper::std_command(&super::super::host_executable()?)?;
        service
            .args(["background-supervisor-host", &id])
            .env_clear()
            .env("XDG_STATE_HOME", state_home)
            .current_dir("/")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        if std::env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|value| !value.is_empty()) {
            service.env("CLAUDE_CONFIG_DIR", &self.config);
        } else if let Some(home) = std::env::home_dir() {
            service.env("HOME", home);
        }
        if let Some(disabled) = std::env::var_os("CLAUDE_CODE_DISABLE_CRON") {
            service.env("CLAUDE_CODE_DISABLE_CRON", disabled);
        }
        if let Some(wrapper) = crate::process_wrapper::effective_raw() {
            service.env("CLAUDE_CODE_PROCESS_WRAPPER", wrapper);
        }
        if let Some(disabled) = std::env::var_os("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF") {
            service.env("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF", disabled);
        }
        let gateway = crate::providers::ShellGateway::capture();
        if let Some(gateway) = &gateway {
            gateway.configure_supervisor(&mut service);
        }
        let identity = gateway.and_then(|gateway| gateway.identity());
        let mut service = service.spawn()?;
        let deadline = Instant::now() + START_TIMEOUT + RESPONSE_TIMEOUT;
        loop {
            if self.running()?
                && self.record()?.get("generation").and_then(Value::as_str) == Some(&id)
            {
                return Ok(endpoint.is_some() && endpoint == identity.as_deref());
            }
            if service.try_wait()?.is_some() {
                return Err(io::Error::other(
                    "The background supervisor failed to start. See noa-code daemon logs.",
                ));
            }
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The background supervisor did not report readiness.",
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    pub(super) fn waits_for_stop(&self, timeout: Duration) -> io::Result<bool> {
        let deadline = Instant::now() + timeout;
        while self.running()? {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(POLL);
        }
        Ok(true)
    }

    pub(super) fn workers(&self) -> io::Result<Vec<Job>> {
        let mut live = Vec::new();
        for entry in fs::read_dir(self.path("workers"))? {
            let entry = entry?;
            let name = entry.file_name();
            let Some((id, generation)) = name.to_str().and_then(|name| name.split_once('.')) else {
                continue;
            };
            let Some(job) = super::super::lookup(id)?.filter(|job| {
                job.run
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("run-"))
                    == Some(generation)
            }) else {
                remove(&entry.path())?;
                continue;
            };
            if lock_held(&job.path("supervisor"))? || lock_held(&job.path("lock"))? {
                live.push(job);
            } else {
                remove(&entry.path())?;
            }
        }
        Ok(live)
    }

    pub(super) fn has_clients(&self) -> io::Result<bool> {
        let mut connected = false;
        for entry in fs::read_dir(self.path("clients"))? {
            let path = entry?.path();
            match File::open(&path) {
                Ok(file) if held_exclusively(&file)? => connected = true,
                Ok(_) => remove(&path)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
        }
        Ok(connected)
    }
}
