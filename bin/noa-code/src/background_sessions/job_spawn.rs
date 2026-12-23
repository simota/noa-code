use std::ffi::{OsStr, OsString};
use std::fs::DirBuilder;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};
use std::{fs, io};

use noa_code_agent::{SavedSession, SessionResume};
use serde_json::{Map, Value, json};

use super::launching::{CarriedWork, WorkerHandoff};
use super::reply_delivery::{check_open_conversation, encode_frame};
use super::workers::{request_worker_exit, worker_command};
use super::{
    CARRIED_SCHEDULES, Job, LAUNCH_RESTRICTIONS, POLL, WORKER_STARTUP, daemon, new_file, plugins,
    replies,
};
use crate::model_controls::FastModeHandoff;
use crate::shell_mode::process as shell_process;
use crate::{background_tasks, managed_sessions, settings, tui};

impl Job {
    pub(super) fn spawn(
        &self,
        fork: bool,
        source_identity: Option<&str>,
        args: impl IntoIterator<Item = OsString>,
        gateway_cwd: Option<&Path>,
    ) -> io::Result<()> {
        self.spawn_with_handoff(fork, source_identity, args, None, None, gateway_cwd)
    }

    pub(super) fn spawn_saved(
        &self,
        source: SessionResume,
        mode: settings::LaunchMode,
        reply: Option<&Value>,
    ) -> io::Result<()> {
        let mut args = vec![
            "--bg".into(),
            "--resume".into(),
            source.path().as_os_str().to_owned(),
            "--trust-project-instructions".into(),
        ];
        args.extend(launch_restriction_args(mode));
        self.append_saved_settings_args(&mut args)?;
        let cwd = crate::working_directory(Some(&source.snapshot().config.cwd))?;
        self.spawn_same_conversation(source, args, reply, Some(&cwd), true)
    }

    pub(super) fn spawn_same_conversation(
        &self,
        source: SessionResume,
        args: impl IntoIterator<Item = OsString>,
        reply: Option<&Value>,
        gateway_cwd: Option<&Path>,
        restore_idle_plugins: bool,
    ) -> io::Result<()> {
        let identity = source.storage_identity()?;
        self.spawn_with_handoff(
            false,
            Some(&identity),
            args,
            restore_idle_plugins.then_some(WorkerHandoff::RestoreIdlePlugins),
            reply,
            gateway_cwd,
        )?;
        drop(source);
        Ok(())
    }

    pub(crate) fn record_launch_restrictions(
        &self,
        mode: settings::LaunchMode,
        explicit: Option<&OsStr>,
        sources: Option<&str>,
    ) -> io::Result<()> {
        let settings = explicit.map(saved_settings_override).transpose()?.flatten();
        if mode.bare || mode.safe || mode.restricted || settings.is_some() || sources.is_some() {
            serde_json::to_writer(
                new_file(&self.path(LAUNCH_RESTRICTIONS))?,
                &json!({
                    "bare":mode.bare, "safe":mode.safe, "restricted":mode.restricted,
                    "settings":settings, "setting_sources":sources,
                }),
            )?;
        }
        Ok(())
    }

    pub(super) fn append_saved_settings_args(&self, args: &mut Vec<OsString>) -> io::Result<()> {
        let mut restrictions = settings::read_object(&self.path(LAUNCH_RESTRICTIONS), &self.run)?;
        if let Some(settings) = serde_json::from_value::<Option<OsString>>(
            restrictions.remove("settings").unwrap_or_default(),
        )? {
            args.extend(["--settings".into(), settings]);
        }
        if let Some(sources) = restrictions.get("setting_sources").and_then(Value::as_str) {
            args.extend(["--setting-sources".into(), sources.into()]);
        }
        Ok(())
    }

    pub(super) fn wake(
        &self,
        path: &Path,
        mode: settings::LaunchMode,
        trusted_directory: Option<&Path>,
    ) -> io::Result<(Self, tui::transcript::Transcript)> {
        let source = SessionResume::open(path).map_err(|error| {
            if error.kind() == io::ErrorKind::WouldBlock {
                io::Error::other("This conversation is already open.")
            } else {
                error
            }
        })?;
        let mode = self.wake_mode(source.snapshot(), mode, trusted_directory)?;
        let history = tui::transcript::Transcript::from_saved(source.snapshot());
        self.spawn_saved(source, mode, None)?;
        Ok((Self::open(self.id())?, history))
    }

    pub(super) fn wake_mode(
        &self,
        saved: &SavedSession,
        mode: settings::LaunchMode,
        trusted_directory: Option<&Path>,
    ) -> io::Result<settings::LaunchMode> {
        check_open_conversation(saved)?;
        let cwd = crate::working_directory(Some(&saved.config.cwd))?;
        crate::trust_background_workspace(&cwd, trusted_directory == Some(cwd.as_path()))?;
        self.relaunch_mode(mode)
    }

    pub(super) fn relaunch_mode(
        &self,
        mode: settings::LaunchMode,
    ) -> io::Result<settings::LaunchMode> {
        let restrictions = settings::read_object(&self.path(LAUNCH_RESTRICTIONS), &self.run)?;
        Ok(settings::LaunchMode {
            bare: mode.bare || restrictions.get("bare") == Some(&Value::Bool(true)),
            safe: mode.safe || restrictions.get("safe") == Some(&Value::Bool(true)),
            restricted: mode.restricted
                || restrictions.get("restricted") == Some(&Value::Bool(true)),
            ..mode
        })
    }

    pub(super) fn check_fresh_restart(&self) -> io::Result<()> {
        if self.last_result().is_some_and(|result| !result.failed) {
            return Err(io::Error::other(
                "This session's saved conversation is no longer on disk.",
            ));
        }
        let path = managed_sessions::Store::from_environment()?.transcript_path(self.id(), true);
        match fs::symlink_metadata(path.parent().expect("session transcript directory")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Session storage already exists without a readable transcript.",
            )),
        }
    }

    pub(super) fn restart_fresh(
        &self,
        mode: settings::LaunchMode,
        trusted_directory: Option<&Path>,
    ) -> io::Result<Self> {
        let cwd = crate::working_directory(Some(&self.recorded_cwd()?))?;
        crate::trust_background_workspace(&cwd, trusted_directory == Some(cwd.as_path()))?;
        let mut args = vec![
            "--bg".into(),
            "--background-restart-empty".into(),
            "--cwd".into(),
            cwd.as_os_str().to_owned(),
        ];
        if let Some(name) = self.display_name(&self.metadata()?)? {
            args.extend(["--name".into(), name.into()]);
        }
        args.extend(launch_restriction_args(self.relaunch_mode(mode)?));
        self.append_saved_settings_args(&mut args)?;
        self.spawn(false, None, args, Some(&cwd))?;
        Self::open(self.id())
    }

    pub(super) fn spawn_with_handoff(
        &self,
        fork: bool,
        source_identity: Option<&str>,
        args: impl IntoIterator<Item = OsString>,
        handoff: Option<WorkerHandoff<'_>>,
        reply: Option<&Value>,
        gateway_cwd: Option<&Path>,
    ) -> io::Result<()> {
        let shell = self.is_shell()?;
        let gateway = (!shell)
            .then(crate::providers::ShellGateway::capture)
            .flatten();
        let scope = if gateway.is_some() {
            Some(self.gateway_scope(gateway_cwd)?)
        } else {
            None
        };
        let endpoint = gateway
            .as_ref()
            .filter(|_| scope.as_ref().is_some_and(|(_, same)| *same))
            .and_then(crate::providers::ShellGateway::identity);
        let launch = daemon::begin_launch(endpoint.as_deref())?;
        let generation = managed_sessions::random_session_id()?;
        let mut command = worker_command(self.id(), &generation, fork, source_identity)?;
        if !shell {
            crate::providers::ShellGateway::scope_cloud_environment(
                gateway.as_ref(),
                launch.gateway_matches,
                &mut command,
            );
        }
        if let Some((directory, same_directory)) = &scope
            && !launch.gateway_matches
        {
            crate::providers::scope_background_gateway(
                &mut command,
                directory,
                *same_directory && endpoint.is_some(),
            );
        }
        let directory = self.directory.join(format!("run-{generation}"));
        DirBuilder::new().mode(0o700).create(&directory)?;
        new_file(&directory.join("lock"))?;
        {
            let mut input = new_file(&directory.join("input"))?;
            if !fork
                && !shell
                && let Some(source_identity) = source_identity
            {
                replies::stage(self, &generation, source_identity, &mut input)?;
            }
            if let Some(reply) = reply {
                input.write_all(&encode_frame(reply)?)?;
            }
        }
        new_file(&directory.join("supervisor"))?;
        let log = new_file(&directory.join("output"))?;
        let diagnostics = new_file(&directory.join("diagnostics"))?;
        let mut extra_body = None;
        let mut staged_plugins = None;
        if matches!(handoff, Some(WorkerHandoff::RestoreIdlePlugins)) {
            self.request_plugin_restore(&directory)?;
        }
        if let Some(WorkerHandoff::Foreground(CarriedWork {
            tasks: work,
            prompts: queued_prompts,
            plugins,
            fast_mode,
            extra_body: fields,
        })) = handoff
        {
            staged_plugins = self::plugins::stage_carried(&directory, plugins)?;
            extra_body = fields.as_ref().map(serde_json::to_vec).transpose()?;
            write_carried_work(&directory, &fast_mode, work, queued_prompts)?;
        }
        if shell {
            new_file(&directory.join("terminal"))?;
        }
        let pending = self.directory.join(format!("current-{generation}"));
        new_file(&pending)?.write_all(generation.as_bytes())?;
        fs::rename(&pending, self.directory.join("current"))?;
        command.arg("--supervise");
        if extra_body.is_some() {
            command.arg("--carry-extra-body").stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }
        let mut child = command
            .env("CLAUDE_JOB_DIR", &self.directory)
            .arg("--")
            .args(staged_plugins.iter().flat_map(|(_, args)| args))
            .args(args)
            .process_group(0)
            .stderr(diagnostics)
            .stdout(log)
            .spawn()?;
        let transfer = extra_body
            .map(|bytes| {
                let mut input = child.stdin.take().expect("piped request body handoff");
                std::thread::Builder::new().spawn(move || input.write_all(&bytes))
            })
            .transpose()?;
        wait_for_worker_start(&directory, &mut child)?;
        if let Some(transfer) = transfer {
            transfer.join().expect("request body handoff writer")?;
        }
        if let Some((staging, _)) = staged_plugins {
            drop(staging.keep());
        }
        Ok(())
    }

    fn gateway_scope(&self, gateway_cwd: Option<&Path>) -> io::Result<(PathBuf, bool)> {
        Ok(match gateway_cwd {
            Some(cwd) => {
                let shell = std::env::current_dir()?;
                let origin = self.gateway_origin(cwd)?;
                let same_directory = shell == cwd || shell == origin;
                (origin, same_directory)
            }
            None => (self.cwd()?, true),
        })
    }

    fn gateway_origin(&self, cwd: &Path) -> io::Result<PathBuf> {
        let directory = self.cwd()?;
        let checkout = format!("background-{}", self.id());
        if let Some(root) = crate::worktree::location(cwd)
            && root.file_name() == Some(OsStr::new(&checkout))
            && let Ok(repository) = crate::worktree::Repository::open(root)
            && repository.checkout == root
            && repository.main_checkout().is_some_and(|main| {
                directory.starts_with(main)
                    && main.join(".claude/worktrees").join(&checkout) == root
            })
        {
            return Ok(directory);
        }
        Ok(cwd.to_owned())
    }
}

pub(super) fn launch_restriction_args(
    mode: settings::LaunchMode,
) -> impl Iterator<Item = OsString> {
    [
        ("--bare", mode.bare),
        ("--safe-mode", mode.safe),
        ("--restricted", mode.restricted),
    ]
    .into_iter()
    .filter(|&(_, enabled)| enabled)
    .map(|(flag, _)| OsString::from(flag))
}

pub(super) fn saved_settings_override(value: &OsStr) -> io::Result<Option<OsString>> {
    if settings::inline_override(value).is_none() {
        return std::path::absolute(value).map(|path| Some(path.into_os_string()));
    }
    let (_, layer) = settings::read_override(value).map_err(io::Error::other)?;
    let Some(permissions) = layer.get("permissions") else {
        return Ok(None);
    };
    let restrictions: Map<_, _> = ["deny", "ask"]
        .into_iter()
        .filter_map(|kind| {
            let rules: Vec<_> = permissions[kind]
                .as_array()?
                .iter()
                .filter(|rule| {
                    let Some(rule) = rule.as_str().map(str::trim) else {
                        return false;
                    };
                    let tool = rule
                        .strip_suffix(')')
                        .and_then(|rule| rule.split_once('('))
                        .map_or(rule, |(tool, _)| tool.trim());
                    matches!(tool, "Read" | "read")
                })
                .cloned()
                .collect();
            (!rules.is_empty()).then(|| (kind.to_owned(), Value::Array(rules)))
        })
        .collect();
    Ok((!restrictions.is_empty()).then(|| json!({"permissions":restrictions}).to_string().into()))
}

fn write_carried_work(
    directory: &Path,
    fast_mode: &FastModeHandoff,
    work: &background_tasks::Handoff,
    queued_prompts: &[crate::ide::CarriedPrompt],
) -> io::Result<()> {
    serde_json::to_writer(
        new_file(&directory.join("carried-fast-mode"))?,
        &fast_mode.record(),
    )?;
    serde_json::to_writer(
        new_file(&directory.join(CARRIED_SCHEDULES))?,
        &work.schedules,
    )?;
    if let Some(team) = &work.team {
        serde_json::to_writer(new_file(&directory.join("carried-team"))?, &team.record())?;
    }
    if !work.shells.is_empty() {
        let records = work
            .shells
            .iter()
            .map(shell_process::Offer::record)
            .collect::<Vec<_>>();
        serde_json::to_writer(new_file(&directory.join("carried-shells"))?, &records)?;
    }
    if !work.agents.is_empty() {
        let records = work
            .agents
            .iter()
            .map(background_tasks::agent_handoff::Offer::record)
            .collect::<Vec<_>>();
        serde_json::to_writer(new_file(&directory.join("carried-agents"))?, &records)?;
    }
    if !queued_prompts.is_empty() {
        serde_json::to_writer(
            new_file(&directory.join("carried-prompts"))?,
            &queued_prompts
                .iter()
                .map(crate::ide::CarriedPrompt::record)
                .collect::<Vec<_>>(),
        )?;
    }
    Ok(())
}

fn wait_for_worker_start(directory: &Path, child: &mut Child) -> io::Result<()> {
    let deadline = Instant::now() + WORKER_STARTUP + Duration::from_secs(1);
    while !directory.join("worker").is_file() {
        if child.try_wait()?.is_some() {
            return Err(io::Error::other(
                "Background worker failed to start. See its logs.",
            ));
        }
        if Instant::now() >= deadline {
            request_worker_exit(&directory.join("force-stop"))?;
            return Err(io::Error::other(
                "Background worker did not report readiness.",
            ));
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}
