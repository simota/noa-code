use std::io::{self, Write};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Child, ExitCode, ExitStatus};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Instant;

use noa_code_core::file_lock::FileLock;
use serde_json::{Map, Value, json};
use tokio::signal::unix::{SignalKind, signal as register_signal};

use super::{
    Instance, POLL, RESPONSE_TIMEOUT, Registration, START_TIMEOUT, lock_held, managed_sessions,
    open_lock, settings,
};

static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn stop_host(signal: i32) {
    STOP_SIGNAL.store(signal, Ordering::Relaxed);
}

pub(super) fn install_stop_handlers() -> io::Result<()> {
    unsafe extern "C" {
        fn signal(number: i32, handler: extern "C" fn(i32)) -> usize;
    }
    for kind in [SignalKind::terminate(), SignalKind::interrupt()] {
        if unsafe { signal(kind.as_raw_value(), stop_host) } == usize::MAX {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

pub(super) fn stop_signal() -> i32 {
    STOP_SIGNAL.load(Ordering::Relaxed)
}

pub(super) fn lease_path(instance: &Instance, generation: &str) -> io::Result<PathBuf> {
    let generation = managed_sessions::parse_session_id(generation).map_err(io::Error::other)?;
    Ok(instance.path(&format!("host-{generation}")))
}

pub(super) fn run(
    instance: &Instance,
    generation: &str,
    startup_gate: Option<FileLock>,
) -> io::Result<ExitCode> {
    let path = lease_path(instance, generation)?;
    let _lease = FileLock::try_exclusive(open_lock(&path)?)?;
    let _registration = Registration(path);
    if instance.running()? {
        return Err(io::Error::other(
            "A background supervisor is already running.",
        ));
    }
    let reactor = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()?;
    let _child_events = {
        let _reactor = reactor.enter();
        register_signal(SignalKind::child())?
    };
    install_stop_handlers()?;
    let mut command =
        crate::process_wrapper::std_command(&crate::background_sessions::host_executable()?)?;
    command.args(["background-supervisor", generation, "--hosted"]);
    if let Some(path) = &instance.log_file {
        command.arg("--supervisor-log-file").arg(path);
    }
    if let Some(path) = &instance.configuration_file {
        command.arg("--supervisor-configuration-file").arg(path);
    }
    if instance.foreground {
        command.arg("--supervisor-foreground");
    }
    let mut child = command.spawn()?;
    let status = monitor(instance, generation, &mut child, startup_gate);
    if status.is_err() && child.try_wait().is_ok_and(|status| status.is_none()) {
        child.kill()?;
        child.wait()?;
    }
    status
}

fn monitor(
    instance: &Instance,
    generation: &str,
    child: &mut Child,
    mut startup_gate: Option<FileLock>,
) -> io::Result<ExitCode> {
    let pid = child.id();
    let deadline = Instant::now() + START_TIMEOUT;
    let mut started = false;
    let mut refused = Map::new();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(exit_code(status));
        }
        let signal = stop_signal();
        if signal != 0 {
            if let Err(error) = crate::shutdown::request_terminate(child.id())
                && child.try_wait()?.is_none()
            {
                return Err(error);
            }
            let deadline = Instant::now() + super::STOP_TIMEOUT;
            while child.try_wait()?.is_none() {
                if Instant::now() >= deadline {
                    child.kill()?;
                    child.wait()?;
                    break;
                }
                std::thread::sleep(POLL);
            }
            return Ok(ExitCode::from(
                128 + u8::try_from(signal).expect("stop signal"),
            ));
        }

        if !started {
            let state = instance.record()?;
            if state.get("generation").and_then(Value::as_str) == Some(generation)
                && state.get("pid") == Some(&json!(pid))
                && instance.running()?
            {
                started = true;
                drop(startup_gate.take());
            } else if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The hosted supervisor did not report readiness.",
                ));
            }
        } else {
            let request =
                settings::read_object(&instance.path("force-stop.json"), &instance.directory)?;
            if request.get("generation").and_then(Value::as_str) == Some(generation)
                && request != refused
            {
                if request.get("pid") == Some(&json!(pid)) {
                    child.kill()?;
                    let status = child.wait()?;
                    writeln!(
                        instance.log()?,
                        "Host stopped its supervisor process {pid}."
                    )?;
                    return Ok(exit_code(status));
                }
                settings::replace_object(&instance.path("force-refused.json"), &request)?;
                refused = request;
            }
        }
        std::thread::sleep(POLL);
    }
}

fn exit_code(status: ExitStatus) -> ExitCode {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}

pub(super) fn terminate(instance: &Instance, generation: &str, pid: u32) -> io::Result<()> {
    let path = lease_path(instance, generation)?;
    if !lock_held(&path)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("The host could not verify supervisor {pid} and did not signal it."),
        ));
    }
    let nonce = managed_sessions::random_session_id()?;
    let request = json!({"generation":generation, "pid":pid, "nonce":nonce});
    let request = request.as_object().expect("supervisor force request");
    settings::replace_object(&instance.path("force-stop.json"), request)?;
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    while instance.running()? {
        let refused =
            settings::read_object(&instance.path("force-refused.json"), &instance.directory)?;
        if refused == *request {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Process {pid} could not be verified as the supervisor and was not signalled."
                ),
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The supervisor host did not confirm that its child exited.",
            ));
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}
