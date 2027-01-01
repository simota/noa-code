use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use noa_code_core::file_lock::{FileLock, LockError};
use serde_json::{Map, Value, json};

use super::super::{Job, idle, request_stop, settings};
use super::instance::Instance;
use super::{
    KEEP_WORKERS, KEEP_WORKERS_REFUSED, MAINTENANCE_INTERVAL, POLL, RECONNECT_WINDOW, STOP_TIMEOUT,
    configuration, gateway, host, keep_workers_on_stop, unix_seconds,
};

pub(super) fn serve(
    instance: &Instance,
    generation: &str,
    lease: FileLock,
) -> io::Result<ExitCode> {
    host::install_stop_handlers()?;
    let mut log = instance.log()?;
    writeln!(
        log,
        "Supervisor started (pid {}, version {}).",
        std::process::id(),
        env!("CARGO_PKG_VERSION")
    )?;
    let mut monitors = HashMap::<PathBuf, idle::Monitor>::new();
    let mut idle_since = Instant::now();
    let mut next_maintenance = idle_since;
    let mut configuration = configuration::Watch::new(
        instance
            .configuration_file
            .clone()
            .unwrap_or_else(|| instance.config.join("daemon.json")),
    );
    let mut last_probe = Map::new();
    let startup_gateway =
        crate::providers::ShellGateway::capture().and_then(|gateway| gateway.identity());
    let mut comparison = None;
    loop {
        let signal = host::stop_signal();
        if signal != 0 {
            configuration.schedules.stop(false, &mut log)?;
            return Ok(ExitCode::from(
                128 + u8::try_from(signal).expect("stop signal"),
            ));
        }
        if !instance.directory.try_exists()? {
            return Ok(ExitCode::SUCCESS);
        }
        let request = settings::read_object(&instance.path("stop.json"), &instance.directory)?;
        if request.get("generation").and_then(Value::as_str) == Some(generation) {
            let keep_workers =
                keep_workers_on_stop(&request, super::super::bg_exit_handoff_disabled());
            let deadline = Instant::now() + STOP_TIMEOUT - Duration::from_secs(1);
            if !keep_workers {
                if request.get(KEEP_WORKERS) == Some(&Value::Bool(true)) {
                    let mut answer = request.clone();
                    answer.insert(KEEP_WORKERS_REFUSED.into(), Value::Bool(true));
                    settings::replace_object(&instance.path("stop.json"), &answer)?;
                }
                request_worker_stops(instance)?;
            }
            configuration.schedules.stop(keep_workers, &mut log)?;
            if !keep_workers {
                wait_for_worker_stops(instance, deadline)?;
            }
            writeln!(log, "Supervisor stopped (keep workers: {keep_workers}).")?;
            return Ok(ExitCode::SUCCESS);
        }
        answer_probe(
            instance,
            generation,
            &mut last_probe,
            &mut comparison,
            startup_gateway.as_deref(),
        )?;
        let now = Instant::now();
        if now >= next_maintenance {
            let workers = instance.workers()?;
            let epoch = unix_seconds() as i64;
            configuration.poll(now, epoch, workers.len(), &mut log)?;
            configuration.schedules.poll(instance, epoch, &mut log)?;
            poll_monitors(&mut monitors, &workers, now, &mut log)?;
            if configuration.schedules.running()
                || (instance.foreground && configuration.schedules.configured() > 0)
                || !workers.is_empty()
                || instance.has_clients()?
            {
                idle_since = now;
            } else if now.duration_since(idle_since) >= RECONNECT_WINDOW {
                match instance.try_gate() {
                    Ok(_gate) => {
                        if !instance.has_clients()? && instance.workers()?.is_empty() {
                            writeln!(log, "Supervisor stopped after being idle.")?;
                            drop(lease);
                            return Ok(ExitCode::SUCCESS);
                        }
                        idle_since = now;
                    }
                    Err(LockError::Held(_)) => (),
                    Err(LockError::Failed(error)) => return Err(error),
                }
            }
            next_maintenance = now + MAINTENANCE_INTERVAL;
        }
        std::thread::sleep(POLL);
    }
}

fn answer_probe(
    instance: &Instance,
    generation: &str,
    last_probe: &mut Map<String, Value>,
    comparison: &mut Option<gateway::Comparison>,
    startup_gateway: Option<&OsStr>,
) -> io::Result<()> {
    let probe = settings::read_object(&instance.path("probe.json"), &instance.directory)?;
    if probe.get("generation").and_then(Value::as_str) == Some(generation) && probe != *last_probe {
        let mut reply = probe.clone();
        if probe.get("checkGateway") == Some(&Value::Bool(true)) {
            let nonce = probe
                .get("nonce")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let matches = gateway::Comparison::poll(comparison, instance, nonce, startup_gateway)
                .unwrap_or(Some(false));
            if let Some(matches) = matches {
                reply.insert("gatewayMatches".into(), json!(matches));
            }
        }
        if reply.get("checkGateway") != Some(&Value::Bool(true))
            || reply.contains_key("gatewayMatches")
        {
            settings::replace_object(&instance.path("probe-reply.json"), &reply)?;
            *comparison = None;
            *last_probe = probe;
        }
    }
    Ok(())
}

fn poll_monitors(
    monitors: &mut HashMap<PathBuf, idle::Monitor>,
    workers: &[Job],
    now: Instant,
    log: &mut File,
) -> io::Result<()> {
    monitors.retain(|run, _| workers.iter().any(|job| &job.run == run));
    for job in workers {
        match job.is_shell() {
            Ok(false) => monitors
                .entry(job.run.clone())
                .or_default()
                .poll(job, now, log)?,
            Ok(true) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => writeln!(
                log,
                "Cannot inspect background worker {}: {error}",
                job.short_id()
            )?,
        }
    }
    Ok(())
}

pub(super) fn stop_workers(instance: &Instance) -> io::Result<()> {
    let deadline = Instant::now() + STOP_TIMEOUT - Duration::from_secs(1);
    request_worker_stops(instance)?;
    wait_for_worker_stops(instance, deadline)
}

fn request_worker_stops(instance: &Instance) -> io::Result<()> {
    for worker in instance.workers()? {
        if let Err(error) = request_stop(&worker)
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }
    }
    Ok(())
}

fn wait_for_worker_stops(instance: &Instance, deadline: Instant) -> io::Result<()> {
    while !instance.workers()?.is_empty() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Background workers did not stop.",
            ));
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}
