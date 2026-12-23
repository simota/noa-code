use std::ffi::c_int;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Args, Subcommand};
use noa_code_core::file_lock::FileLock;
use serde_json::{Map, Value, json};

use super::{managed_sessions, settings};
use supervisor::serve;

mod clients;
mod configuration;
mod control;
mod gateway;
mod host;
mod instance;
mod locks;
mod logs;
mod schedules;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod service;
mod supervisor;

use clients::Registration;
pub(crate) use clients::connect;
pub(super) use clients::{Host, begin_launch, register};
pub(crate) use control::execute;
use instance::Instance;
use locks::{lock_held, open_lock, stable_hash};
pub(crate) use schedules::prepare_worker as prepare_schedule_worker;

pub(super) const POLL: Duration = Duration::from_millis(100);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);
const RECONNECT_WINDOW: Duration = Duration::from_secs(60);
const START_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(12);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(target_os = "macos")]
const O_NONBLOCK: c_int = 4;

#[cfg(not(target_os = "macos"))]
const O_NONBLOCK: c_int = 0o4000;

const CAN_VERIFY_PIDFD: bool = cfg!(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64")
));

#[derive(Args)]
pub(crate) struct Arguments {
    /// Configuration file for the supervisor (default: daemon.json in the config directory)
    #[arg(long, global = true, value_name = "PATH")]
    json_path: Option<PathBuf>,
    /// Log file to write or follow
    #[arg(long, global = true, value_name = "PATH")]
    log_file: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

impl Arguments {
    #[cfg(all(
        target_os = "linux",
        target_pointer_width = "64",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub(crate) fn can_run_foreground(&self) -> bool {
        matches!(self.command, None | Some(Command::Run { .. }))
    }
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Show the running supervisor and its workers
    Status,
    /// Follow the supervisor log
    Logs,
    /// Remove the supervisor's installed user service
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Uninstall,
    /// Stop the supervisor and its workers
    Stop {
        /// Allow stopping an on-demand supervisor
        #[arg(long)]
        any: bool,
        /// Leave workers running for a replacement supervisor
        #[arg(long)]
        keep_workers: bool,
    },
    /// Run the supervisor in the foreground
    Run {
        /// Configuration file to load when --json-path is absent
        #[arg(value_name = "JSON_PATH")]
        configuration: Option<PathBuf>,
    },
}

fn startup(instance: &Instance, generation: &str, hosted: bool) -> io::Result<FileLock> {
    let lease = FileLock::try_exclusive(open_lock(&instance.path("lease"))?)?;
    let data = json!({
        "generation":generation,
        "pid":std::process::id(),
        "version":env!("CARGO_PKG_VERSION"),
        "started":unix_seconds(),
        "probe":true,
        "gatewayProbe":true,
        "hosted":hosted,
    });
    settings::replace_object(
        &instance.path("state.json"),
        data.as_object().expect("supervisor record"),
    )?;
    Ok(lease)
}

pub(crate) fn run(
    generation: &str,
    hosted: bool,
    log_file: Option<PathBuf>,
    configuration_file: Option<PathBuf>,
    foreground: bool,
) -> io::Result<ExitCode> {
    let mut instance = Instance::locate()?;
    if hosted && !lock_held(&host::lease_path(&instance, generation)?)? {
        return Err(io::Error::other("The supervisor host is not running."));
    }
    instance.log_file = log_file;
    instance.configuration_file = configuration_file;
    instance.foreground = foreground;
    let lease = startup(&instance, generation, hosted)?;
    serve(&instance, generation, lease)
}

pub(crate) fn run_host(generation: &str) -> io::Result<ExitCode> {
    host::run(&Instance::locate()?, generation, None)
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn keep_workers_on_stop(request: &Map<String, Value>, disable_handoff: bool) -> bool {
    request.get("keepWorkers") == Some(&Value::Bool(true)) && !disable_handoff
}

#[cfg(test)]
mod tests;
