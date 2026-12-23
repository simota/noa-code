use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Instant;
use std::{fs, io};

use super::super::{managed_sessions, new_file};
use super::instance::Instance;
use super::locks::remove;
use super::{MAINTENANCE_INTERVAL, RECONNECT_WINDOW};
use noa_code_core::file_lock::FileLock;

pub(in crate::background_sessions) struct Launch {
    instance: Instance,
    _gate: FileLock,
    pub(in crate::background_sessions) gateway_matches: bool,
}

pub(in crate::background_sessions) fn begin_launch(endpoint: Option<&OsStr>) -> io::Result<Launch> {
    let instance = Instance::locate()?;
    instance.prepare()?;
    let gate = instance.gate()?;
    let gateway_matches = instance.ensure(endpoint)?;
    Ok(Launch {
        instance,
        _gate: gate,
        gateway_matches,
    })
}

pub(super) struct Registration(pub(super) PathBuf);

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = remove(&self.0);
    }
}

pub(crate) struct Client {
    _registration: Registration,
    _lease: FileLock,
}

pub(crate) fn connect() -> io::Result<Client> {
    let launch = begin_launch(None)?;
    let instance = &launch.instance;
    let id = managed_sessions::random_session_id()?;
    let pending = Registration(instance.path(&format!("client-{id}")));
    let lease = FileLock::exclusive(new_file(&pending.0)?)?;
    let path = instance.path("clients").join(id);
    fs::rename(&pending.0, &path)?;
    Ok(Client {
        _registration: Registration(path),
        _lease: lease,
    })
}

pub(in crate::background_sessions) struct Host {
    instance: Instance,
    _registration: Registration,
    next_check: Instant,
    disconnected: Option<Instant>,
}

pub(in crate::background_sessions) fn register(id: &str, generation: &str) -> io::Result<Host> {
    let instance = Instance::locate()?;
    let path = instance.path("workers").join(format!("{id}.{generation}"));
    new_file(&path)?;
    Ok(Host {
        instance,
        _registration: Registration(path),
        next_check: Instant::now(),
        disconnected: None,
    })
}

impl Host {
    pub(in crate::background_sessions) fn expired(&mut self, now: Instant) -> io::Result<bool> {
        if now < self.next_check {
            return Ok(false);
        }
        self.next_check = now + MAINTENANCE_INTERVAL;
        Ok(disconnected_for_too_long(
            &mut self.disconnected,
            now,
            self.instance.running()?,
        ))
    }
}

pub(super) fn disconnected_for_too_long(
    disconnected: &mut Option<Instant>,
    now: Instant,
    running: bool,
) -> bool {
    if running {
        *disconnected = None;
        return false;
    }
    now.duration_since(*disconnected.get_or_insert(now)) >= RECONNECT_WINDOW
}
