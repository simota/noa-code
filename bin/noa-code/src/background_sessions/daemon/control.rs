use std::io::{self, IsTerminal};
use std::path::Path;
use std::process::ExitCode;

use serde_json::{Map, Value, json};

use super::super::{managed_sessions, settings};
use super::instance::Instance;
use super::logs::logs;
use super::supervisor::{serve, stop_workers};
use super::{
    Arguments, CAN_VERIFY_PIDFD, Command, KEEP_WORKERS, KEEP_WORKERS_REFUSED, RESPONSE_TIMEOUT,
    STOP_TIMEOUT, host, service, startup, unix_seconds,
};
use crate::settings::DISABLE_BG_EXIT_HANDOFF_ENV;

pub(crate) fn execute(arguments: &Arguments) -> io::Result<ExitCode> {
    let mut instance = Instance::locate()?;
    let command = arguments.command.as_ref().unwrap_or_else(|| {
        if io::stdin().is_terminal() {
            &Command::Status
        } else {
            &Command::Run {
                configuration: None,
            }
        }
    });
    let positional = match command {
        Command::Run { configuration } => configuration.as_deref(),
        _ => None,
    };
    let resolve = |path: &Path| {
        if path.is_absolute() {
            return Ok(path.to_owned());
        }
        let cwd = std::env::current_dir()?.canonicalize()?;
        if !settings::workspace_trusted(&cwd, Some(&instance.config)) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "A relative daemon config or log path needs a trusted folder. Give the full path or open noa-code here once to trust this folder.",
            ));
        }
        Ok(cwd.join(path))
    };
    instance.log_file = arguments.log_file.as_deref().map(resolve).transpose()?;
    instance.configuration_file = arguments
        .json_path
        .as_deref()
        .or(positional)
        .map(resolve)
        .transpose()?;
    match command {
        Command::Status => return status(&instance),
        Command::Logs => logs(&instance.log_path())?,
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        Command::Uninstall => service::uninstall()?,
        Command::Stop { any, keep_workers } => stop(&instance, *any, *keep_workers)?,
        Command::Run { .. } => {
            instance.foreground = true;
            instance.prepare()?;
            let gate = instance.gate()?;
            let generation = managed_sessions::random_session_id()?;
            if !CAN_VERIFY_PIDFD {
                return host::run(&instance, &generation, Some(gate));
            }
            let lease = startup(&instance, &generation, false)?;
            drop(gate);
            return serve(&instance, &generation, lease);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn status(instance: &Instance) -> io::Result<ExitCode> {
    if !instance.directory.try_exists()? {
        println!("Supervisor is not running.");
        return Ok(ExitCode::FAILURE);
    }
    let _gate = instance.gate()?;
    if !instance.running()? {
        println!("Supervisor is not running.");
        return Ok(ExitCode::FAILURE);
    }
    let state = instance.record()?;
    if instance.probe(&state, None)?.is_none() {
        if instance.running()? {
            return Err(unresponsive());
        }
        println!("Supervisor is not running.");
        return Ok(ExitCode::FAILURE);
    }
    let pid = supervisor_pid(&state)?;
    let version = state
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let started = state
        .get("started")
        .and_then(Value::as_u64)
        .unwrap_or_default();
    println!(
        "Supervisor running (pid {pid}, version {version}, uptime {}s).",
        unix_seconds().saturating_sub(started)
    );
    if version != env!("CARGO_PKG_VERSION") {
        println!(
            "This noa-code is version {}. Run noa-code daemon stop --any to restart the supervisor.",
            env!("CARGO_PKG_VERSION")
        );
    }
    println!(
        "State directory: {}",
        crate::tui::safe_text(&instance.directory.to_string_lossy())
    );
    println!("Background workers: {}", instance.workers()?.len());
    Ok(ExitCode::SUCCESS)
}

fn stop(instance: &Instance, any: bool, keep_workers: bool) -> io::Result<()> {
    if !instance.directory.try_exists()? {
        println!("Supervisor is not running.");
        return Ok(());
    }
    let _gate = instance.gate()?;
    if !instance.running()? {
        println!("Supervisor is not running.");
        return Ok(());
    }
    if !any {
        return Err(io::Error::other(
            "Use noa-code daemon stop --any to stop the on-demand supervisor.",
        ));
    }
    let state = instance.record()?;
    let generation = generation(&state)?;
    let request = json!({"generation":generation,KEEP_WORKERS:keep_workers});
    settings::replace_object(
        &instance.path("stop.json"),
        request.as_object().expect("supervisor stop request"),
    )?;
    let timeout = if keep_workers {
        RESPONSE_TIMEOUT
    } else {
        STOP_TIMEOUT
    };
    let mut stopped = instance.waits_for_stop(timeout)?;
    let refused = keep_workers
        && settings::read_object(&instance.path("stop.json"), &instance.directory)?
            .get(KEEP_WORKERS_REFUSED)
            == Some(&Value::Bool(true));
    let keep_workers = keep_workers && !refused;
    if refused && !stopped {
        stopped = instance.waits_for_stop(STOP_TIMEOUT)?;
    }
    if !stopped {
        let pid = supervisor_pid(&state)?;
        let forced = force_stop(instance, &state, generation, pid);
        if let Err(error) = forced
            && instance.running()?
        {
            return Err(error);
        }
        if !instance.waits_for_stop(RESPONSE_TIMEOUT)? {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The supervisor lease is still held after forced termination.",
            ));
        }
        if !keep_workers {
            stop_workers(instance)?;
        }
    }
    if !keep_workers && !instance.workers()?.is_empty() {
        return Err(io::Error::other(
            "The supervisor stopped while background workers were still running.",
        ));
    }
    println!("Supervisor stopped.");
    if refused {
        println!(
            "Background workers were stopped too: the supervisor runs with {DISABLE_BG_EXIT_HANDOFF_ENV}, which overrides --keep-workers."
        );
    }
    Ok(())
}

fn force_stop(
    instance: &Instance,
    state: &Map<String, Value>,
    generation: &str,
    pid: u32,
) -> io::Result<()> {
    if state.get("hosted") == Some(&Value::Bool(true)) {
        let result = host::terminate(instance, generation, pid);
        if !CAN_VERIFY_PIDFD
            || !result.as_ref().is_err_and(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::TimedOut
                )
            })
        {
            return result;
        }
    }
    crate::shutdown::terminate_background_supervisor(pid, generation, &instance.path("lease"))
}

pub(super) fn generation(state: &Map<String, Value>) -> io::Result<&str> {
    state
        .get("generation")
        .and_then(Value::as_str)
        .ok_or_else(|| io::Error::other("The supervisor did not publish its generation."))
}

fn supervisor_pid(state: &Map<String, Value>) -> io::Result<u32> {
    state
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or_else(|| io::Error::other("The supervisor did not publish its PID."))
}

pub(super) fn unresponsive() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "The background supervisor did not respond. Run noa-code daemon stop --any --keep-workers, then open Agent View again.",
    )
}
