use std::ffi::OsString;
use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode};
use std::time::{Duration, Instant};
use std::{fs, io};

use noa_code_agent::{Session, SessionResume};
use noa_code_core::file_lock::FileLock;
use serde_json::json;

use super::job_spawn::launch_restriction_args;
use super::listing::{jobs, resolve};
use super::reply_delivery::check_open_conversation;
use super::{Job, POLL, SUPERVISOR_POLL, WORKER_STARTUP, create_marker, daemon, idle, plugins};
use crate::settings;

pub(crate) fn stop(target: &str) -> io::Result<()> {
    let job = resolve(target)?;
    let _operation = job.operation()?;
    stop_run(&Job::open(job.id())?)
}

pub(super) fn stop_run(job: &Job) -> io::Result<()> {
    idle::settle(job)?;
    if job.active()? {
        request_stop(job)?;
        wait_for_stop(job, Duration::from_secs(10))?;
    }
    job.clear_idle_plugin_dirs()
}

pub(super) fn request_stop(job: &Job) -> io::Result<()> {
    create_marker(&job.path("stop"))?;
    job.send(&json!({"type":"control_request","request_id":"background-stop","request":{"subtype":"end_session"}}))
}

pub(crate) fn bg_exit_handoff_disabled_value(value: Option<&str>) -> bool {
    value.is_some_and(settings::enabled_switch)
}

pub(crate) fn bg_exit_handoff_disabled() -> bool {
    let value = std::env::var("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF").ok();
    bg_exit_handoff_disabled_value(value.as_deref())
}

pub(crate) fn resolve_host_executable(
    is_macos: bool,
    disable_stable_path: bool,
    home: Option<&Path>,
    current_exe: &Path,
) -> PathBuf {
    if is_macos
        && !disable_stable_path
        && let Some(home) = home
    {
        for candidate in [
            home.join(".local/share/claude/ClaudeCode.app/Contents/MacOS/claude"),
            home.join(".local/share/claude/ClaudeCode.app/Contents/MacOS/noa-code"),
        ] {
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    current_exe.to_path_buf()
}

pub(crate) fn host_executable() -> io::Result<PathBuf> {
    let current = std::env::current_exe()?;
    let disable_stable = settings::disable_bg_stable_path_from_disk(
        crate::claude_config_dir().as_deref(),
        Path::new(settings::managed::DIRECTORY),
    );
    Ok(resolve_host_executable(
        cfg!(target_os = "macos"),
        disable_stable,
        std::env::home_dir().as_deref(),
        &current,
    ))
}

pub(super) fn worker_command(
    id: &str,
    generation: &str,
    fork: bool,
    source_identity: Option<&str>,
) -> io::Result<Command> {
    let mut command = crate::process_wrapper::std_command(&host_executable()?)?;
    command.args(["background-worker", id, generation]);
    if fork {
        command.arg("--fork");
    }
    if let Some(identity) = source_identity {
        command.args(["--source-identity", identity]);
    }
    Ok(command)
}

pub(crate) fn supervise_worker(
    id: &str,
    generation: &str,
    fork: bool,
    source_identity: Option<&str>,
    carry_extra_body: bool,
    args: Vec<OsString>,
) -> io::Result<ExitCode> {
    let job = Job::open_run(id, generation)?;
    let _lease = FileLock::try_exclusive(File::open(job.path("supervisor"))?)?;
    if Job::open(id)?.run != job.run
        || job.path("worker").try_exists()?
        || job.active()?
        || job.path("force-stop").try_exists()?
    {
        return Err(io::Error::other(
            "The background run was superseded before it started.",
        ));
    }
    let result = (|| {
        let mut host = daemon::register(id, generation)?;
        let mut command = worker_command(id, generation, fork, source_identity)?;
        if carry_extra_body {
            command.arg("--carry-extra-body");
        }
        let mut worker = command.arg("--").args(args).process_group(0).spawn()?;
        let result = monitor_worker(&job, &mut worker, &mut host);
        if result.is_err() && worker.try_wait()?.is_none() {
            worker.kill()?;
            worker.wait()?;
        }
        result
    })();
    if let Err(error) = fs::remove_dir_all(job.path(plugins::CARRIED))
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("Cannot remove carried plugin archives: {error}");
    }
    result
}

fn monitor_worker(job: &Job, worker: &mut Child, host: &mut daemon::Host) -> io::Result<ExitCode> {
    let deadline = Instant::now() + WORKER_STARTUP;
    let mut ready = false;
    let mut stopping = false;
    loop {
        if let Some(status) = worker.try_wait()? {
            return Ok(status
                .code()
                .and_then(|code| u8::try_from(code).ok())
                .map_or(ExitCode::FAILURE, ExitCode::from));
        }
        if job.path("force-stop").try_exists()? {
            worker.kill()?;
            worker.wait()?;
            return Ok(ExitCode::FAILURE);
        }
        ready = ready || job.path("worker").try_exists()?;
        if !ready && Instant::now() >= deadline {
            return Err(io::Error::other(
                "Background worker did not report readiness.",
            ));
        }
        if ready && !stopping && host.expired(Instant::now())? {
            request_stop(job)?;
            wait_for_stop(job, Duration::from_secs(10))?;
            stopping = true;
        }
        std::thread::sleep(SUPERVISOR_POLL);
    }
}

pub(super) fn wait_for_stop(job: &Job, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    while job.active()? {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The background session is still stopping.",
            ));
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}

pub(crate) fn respawn(
    target: Option<&str>,
    trust: impl Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let targets = match target {
        Some(target) => vec![resolve(target)?],
        None => jobs()?
            .into_iter()
            .filter(|(_, active, status)| *active && status["kind"] != "shell")
            .map(|(job, _, _)| job)
            .collect(),
    };
    for job in targets {
        let _operation = job.operation()?;
        let job = Job::open(job.id())?;
        if job.is_shell()? {
            return Err(io::Error::other(
                "Start a new shell job to run the command again.",
            ));
        }
        let transcript = job.transcript()?;
        let cwd = if let Some(path) = &transcript {
            let saved = Session::read(path)?;
            check_open_conversation(&saved)?;
            saved.config.cwd
        } else {
            job.check_fresh_restart()?;
            crate::working_directory(Some(&job.recorded_cwd()?))?
        };
        trust(&cwd)?;
        stop_run(&job)?;
        if let Some(path) = transcript {
            job.spawn_saved(
                SessionResume::open(&path)?,
                job.relaunch_mode(settings::LaunchMode::default())?,
                None,
            )?;
        } else {
            let mut args = vec!["--bg".into(), "--session-id".into(), job.id().into()];
            args.extend(launch_restriction_args(
                job.relaunch_mode(settings::LaunchMode::default())?,
            ));
            job.append_saved_settings_args(&mut args)?;
            job.spawn(false, None, args, Some(&cwd))?;
        }
        println!("Restarted background session {}", job.short_id());
    }
    Ok(())
}
