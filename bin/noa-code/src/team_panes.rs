use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use clap::ValueEnum;
use noa_code_core::file_lock::{FileLock, LockError};
use serde_json::{Value, json};

use crate::{
    background_sessions::{self, ChildTask},
    managed_sessions, settings, tui,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub(crate) enum Mode {
    #[default]
    InProcess,
    Auto,
    Tmux,
    Iterm2,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::InProcess => "in-process",
            Self::Auto => "auto",
            Self::Tmux => "tmux",
            Self::Iterm2 => "iterm2",
        }
    }

    fn resolve(self, inside_tmux: bool, inside_iterm: bool) -> Self {
        match self {
            Self::Auto if inside_tmux => Self::Tmux,
            Self::Auto if inside_iterm => Self::Iterm2,
            Self::Auto => Self::InProcess,
            mode => mode,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupNeeded {
    TmuxUnavailable,
    ItermAutomationUnavailable,
    ItermAutomationDenied,
}

impl std::fmt::Display for SetupNeeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TmuxUnavailable => "tmux is required for tmux teammate mode. Install tmux before retrying.",
            Self::ItermAutomationUnavailable => "iTerm2 split panes need the macOS osascript command.",
            Self::ItermAutomationDenied => "Allow this terminal to control iTerm2 in System Settings under Privacy & Security > Automation, then retry.",
        })
    }
}

impl std::error::Error for SetupNeeded {}

impl SetupNeeded {
    pub(crate) fn from_error(error: &io::Error) -> Option<Self> {
        error.get_ref()?.downcast_ref::<Self>().copied()
    }
}

pub(crate) enum SetupDecision {
    Retry,
    InProcess,
}

pub(crate) struct Pane {
    program: PathBuf,
    id: String,
    target: Target,
    endpoint: PathBuf,
    output: File,
    owns_endpoint: bool,
}

enum Target {
    Tmux(Option<String>),
    Iterm2(Option<noa_code_tools::TempDir>),
}

pub(crate) enum CarriedPane {
    Tmux { id: String, detached: bool },
    Iterm2 { id: String },
}

impl CarriedPane {
    pub(crate) fn record(&self) -> Value {
        match self {
            Self::Tmux { id, detached } => json!({"mode":"tmux","id":id,"detached":detached}),
            Self::Iterm2 { id } => json!({"mode":"iterm2","id":id}),
        }
    }

    pub(crate) fn from_record(record: &Value) -> io::Result<Self> {
        let invalid = || io::Error::other("Invalid carried teammate pane");
        let id = record["id"].as_str().ok_or_else(invalid)?.to_owned();
        match record["mode"].as_str() {
            Some("tmux") if valid_pane_id(&id) => Ok(Self::Tmux {
                id,
                detached: record["detached"].as_bool().ok_or_else(invalid)?,
            }),
            Some("iterm2") if managed_sessions::parse_session_id(&id).is_ok() => {
                Ok(Self::Iterm2 { id })
            }
            _ => Err(invalid()),
        }
    }

    pub(crate) fn claim(
        self,
        team: &Path,
        session: &str,
        member: &str,
        name: &str,
    ) -> io::Result<Pane> {
        let endpoint = client_directory(team, member)?;
        if client_name(&endpoint)? != name {
            return Err(io::Error::other(
                "The carried teammate pane belongs to a different teammate",
            ));
        }
        let output = open_output(&endpoint.join("output"), true)?;
        let (program, id, target) = match self {
            Self::Tmux { id, detached } => (
                PathBuf::from("tmux"),
                id,
                Target::Tmux(detached.then(|| format!("noa-team-{session}"))),
            ),
            Self::Iterm2 { id } => (
                PathBuf::from("/usr/bin/osascript"),
                id,
                Target::Iterm2(None),
            ),
        };
        Ok(Pane {
            program,
            id,
            target,
            endpoint,
            output,
            owns_endpoint: true,
        })
    }
}

const ITERM_SCRIPT: &str = r#"
on run argv
    set operation to item 1 of argv
    set targetID to item 2 of argv
    with timeout of 10 seconds
        tell application id "com.googlecode.iterm2"
            repeat with aWindow in windows
                repeat with aTab in tabs of aWindow
                    repeat with aSession in sessions of aTab
                        if (id of aSession) is targetID then
                            if operation is "close" then
                                close aSession
                                return
                            end if
                            tell aSession to set newPane to split vertically with same profile command (item 3 of argv)
                            return id of newPane
                        end if
                    end repeat
                end repeat
            end repeat
        end tell
    end timeout
    if operation is "split" then error "The iTerm2 session is no longer open"
end run
"#;

impl Pane {
    pub(crate) fn bind_run(&self, run: &Path) -> io::Result<()> {
        let path = self.endpoint.join("client.lock");
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)?;
        let meta = file.metadata()?;
        let key = format!("{:x}-{:x}", meta.dev(), meta.ino());
        background_sessions::register_child_task(run, ChildTask::Pane, OsStr::new(&key), &path)?;
        let owner = background_sessions::child_lock_record(&run.join("lock"))?;
        settings::replace_object(&self.endpoint.join("run-owner"), &owner)
    }

    pub(crate) fn open(
        preference: Mode,
        team: &Path,
        session_id: &str,
        member_id: &str,
        name: &str,
        cwd: &Path,
    ) -> io::Result<Option<Self>> {
        let inside_tmux = crate::tui::in_tmux();
        let inside_iterm =
            std::env::var_os("TERM_PROGRAM").is_some_and(|value| value == "iTerm.app");
        match preference.resolve(inside_tmux, inside_iterm) {
            Mode::InProcess => return Ok(None),
            Mode::Iterm2 => {
                let target = std::env::var("ITERM_SESSION_ID").unwrap_or_default();
                let target = target.rsplit(':').next().expect("session ID suffix");
                if !inside_iterm || managed_sessions::parse_session_id(target).is_err() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "iTerm2 teammate mode requires an iTerm2 session with ITERM_SESSION_ID",
                    ));
                }
                return Self::open_iterm2(
                    Path::new("/usr/bin/osascript"),
                    &std::env::current_exe()?,
                    target,
                    (team, member_id, name, cwd),
                )
                .map(Some);
            }
            Mode::Tmux => {}
            Mode::Auto => unreachable!("resolved teammate mode"),
        }
        let target = std::env::var("TMUX_PANE")
            .ok()
            .filter(|pane| inside_tmux && valid_pane_id(pane));
        if inside_tmux && target.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "TMUX_PANE must identify the current tmux pane",
            ));
        }
        let program = Path::new("tmux");
        let executable = std::env::current_exe()?;
        let session = format!("noa-team-{session_id}");
        Self::open_tmux(
            program,
            &executable,
            target.as_deref(),
            &session,
            (team, member_id, name, cwd),
        )
        .map(Some)
    }

    fn open_tmux(
        program: &Path,
        executable: &Path,
        target: Option<&str>,
        session: &str,
        (team, member_id, name, cwd): (&Path, &str, &str, &Path),
    ) -> io::Result<Self> {
        Self::with_endpoint(program, team, member_id, name, || {
            let mut command = noa_code_core::credential_free_command(program);
            command.current_dir(cwd);
            let detached = target.is_none();
            let existing_session = detached
                && run(noa_code_core::credential_free_command(program).args([
                    "has-session",
                    "-t",
                    &format!("={session}"),
                ]))?
                .status
                .success();
            if detached && !existing_session {
                command.args(["new-session", "-d", "-s", session]);
            } else {
                command.args(["split-window", "-d", "-t"]);
                if let Some(target) = target {
                    command.arg(target);
                } else {
                    command.arg(format!("={session}"));
                }
            }
            command
                .args(["-P", "-F", "#{pane_id}"])
                .arg(executable)
                .arg("team-pane")
                .arg(team)
                .arg(member_id);
            let id = pane_output(run(&mut command)?, "tmux")?;
            if !valid_pane_id(&id) {
                return Err(io::Error::other("tmux returned an invalid pane ID"));
            }
            Ok((id, Target::Tmux(detached.then(|| session.to_owned()))))
        })
    }

    fn open_iterm2(
        program: &Path,
        executable: &Path,
        parent: &str,
        (team, member_id, name, cwd): (&Path, &str, &str, &Path),
    ) -> io::Result<Self> {
        Self::with_endpoint(program, team, member_id, name, || {
            let launcher = noa_code_tools::tempdir_in("/tmp")?;
            let script = launcher.path().join("start");
            let contents = format!(
                "cd -- {} && exec {} team-pane {} {}\n",
                shell_word(cwd)?,
                shell_word(executable)?,
                shell_word(team)?,
                shell_word(Path::new(member_id))?,
            );
            crate::sessions::write_private(&script, &contents)?;
            let launch = format!("/bin/sh {}", script.display());
            let output = iterm_command(program, "split", parent)
                .arg(launch)
                .stdin(Stdio::null())
                .output()
                .map_err(|error| {
                    if error.kind() == io::ErrorKind::NotFound {
                        io::Error::new(error.kind(), SetupNeeded::ItermAutomationUnavailable)
                    } else {
                        error
                    }
                })?;
            if !output.status.success()
                && String::from_utf8_lossy(&output.stderr)
                    .trim_end()
                    .ends_with("(-1743)")
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    SetupNeeded::ItermAutomationDenied,
                ));
            }
            let id = pane_output(output, "iTerm2")?;
            if managed_sessions::parse_session_id(&id).is_err() || id.eq_ignore_ascii_case(parent) {
                return Err(io::Error::other("iTerm2 returned an invalid new pane ID"));
            }
            Ok((id, Target::Iterm2(Some(launcher))))
        })
    }

    fn with_endpoint(
        program: &Path,
        team: &Path,
        member_id: &str,
        name: &str,
        open: impl FnOnce() -> io::Result<(String, Target)>,
    ) -> io::Result<Self> {
        let endpoint = crate::background_tasks::pane_directory(team, member_id)?;
        let result = (|| {
            crate::sessions::write_private(&endpoint.join("name"), name)?;
            let transcript = OpenOptions::new()
                .create_new(true)
                .append(true)
                .mode(0o600)
                .open(endpoint.join("output"))?;
            let (id, target) = open()?;
            Ok(Self {
                program: program.to_owned(),
                id,
                target,
                endpoint: endpoint.clone(),
                output: transcript,
                owns_endpoint: true,
            })
        })();
        if result.is_err()
            && let Err(error) = fs::remove_dir_all(&endpoint)
        {
            eprintln!("Cannot remove the teammate pane directory: {error}");
        }
        result
    }

    pub(crate) fn tmux_id(&self) -> Option<&str> {
        matches!(self.target, Target::Tmux(_)).then_some(&self.id)
    }

    pub(crate) fn iterm_id(&self) -> Option<&str> {
        matches!(self.target, Target::Iterm2(_)).then_some(&self.id)
    }

    pub(crate) fn attach_session(&self) -> Option<&str> {
        match &self.target {
            Target::Tmux(session) => session.as_deref(),
            Target::Iterm2(_) => None,
        }
    }

    pub(crate) fn closed(&self) -> bool {
        if self.endpoint.join("closed").is_file() {
            return true;
        }
        if !self.endpoint.join("ready").is_file() {
            return false;
        }
        match settings::lock_personal_file(&self.endpoint.join("client.lock")) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
            Err(error) => {
                eprintln!("Cannot check the teammate pane: {error}");
                true
            }
        }
    }

    pub(crate) fn ready_for_handoff(&self) -> bool {
        self.endpoint.join("ready").is_file()
    }

    pub(crate) fn carry(&self) -> CarriedPane {
        match &self.target {
            Target::Tmux(session) => CarriedPane::Tmux {
                id: self.id.clone(),
                detached: session.is_some(),
            },
            Target::Iterm2(_) => CarriedPane::Iterm2 {
                id: self.id.clone(),
            },
        }
    }

    pub(crate) fn release(mut self) {
        self.owns_endpoint = false;
    }

    pub(crate) fn write_response(&self, response: &str) -> io::Result<()> {
        writeln!(&self.output, "\n{}", tui::safe_text(response))
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        if !self.owns_endpoint {
            return;
        }
        match &self.target {
            Target::Tmux(_) => {
                let _ = run(noa_code_core::credential_free_command(&self.program).args([
                    "kill-pane",
                    "-t",
                    &self.id,
                ]));
            }
            Target::Iterm2(_launcher) => {
                let result = iterm_command(&self.program, "close", &self.id)
                    .stdin(Stdio::null())
                    .output()
                    .and_then(|output| pane_output(output, "iTerm2"));
                if let Err(error) = result {
                    eprintln!("Cannot close teammate pane: {error}");
                }
            }
        }
        if let Err(error) = fs::remove_dir_all(&self.endpoint)
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!("Cannot remove the teammate pane directory: {error}");
        }
    }
}

fn shell_word(path: &Path) -> io::Result<String> {
    let word = path.to_str().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "iTerm2 requires UTF-8 paths")
    })?;
    Ok(format!("'{}'", word.replace('\'', "'\\''")))
}

pub(crate) fn iterm_command(program: &Path, operation: &str, id: &str) -> Command {
    let mut command = Command::new(program);
    command.args(["-e", ITERM_SCRIPT, operation, id]);
    command
}

fn pane_output(output: std::process::Output, terminal: &str) -> io::Result<String> {
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{terminal} teammate pane command failed: {}",
            tui::safe_text(&String::from_utf8_lossy(&output.stderr)).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

pub(crate) fn valid_pane_id(id: &str) -> bool {
    id.strip_prefix('%').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn run(command: &mut Command) -> io::Result<std::process::Output> {
    command.stdin(Stdio::null()).output().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(error.kind(), SetupNeeded::TmuxUnavailable)
        } else {
            error
        }
    })
}

pub(crate) fn run_client(team: &Path, member_id: &str) -> io::Result<()> {
    let member_id = managed_sessions::parse_session_id(member_id).map_err(io::Error::other)?;
    let team = settings::private_directory(team)?
        .ok_or_else(|| io::Error::other("The team directory must be private"))?;
    let endpoint = client_directory(&team, &member_id)?;
    let identity = endpoint.symlink_metadata()?;
    let name = client_name(&endpoint)?;
    let mut output = open_output(&endpoint.join("output"), false)?;
    let _client = settings::lock_personal_file(&endpoint.join("client.lock"))?;
    crate::sessions::write_private(&endpoint.join("ready"), "")?;
    println!(
        "Teammate {} · type a message or /exit",
        tui::safe_text(&name)
    );
    let result = relay_client(
        &team,
        &member_id,
        &name,
        (&endpoint, &identity),
        &mut output,
    );
    if !same_endpoint(&endpoint, &identity)? {
        return result;
    }
    match crate::sessions::write_private(&endpoint.join("closed"), "") {
        Err(error) if error.kind() == io::ErrorKind::NotFound => result,
        marker => result.and(marker),
    }
}

fn relay_client(
    team: &Path,
    member: &str,
    name: &str,
    (endpoint, identity): (&Path, &fs::Metadata),
    output: &mut File,
) -> io::Result<()> {
    let mut input = io::stdin().lock();
    let mut pending = Vec::new();
    let mut response = Vec::new();
    while pane_is_live(endpoint, identity)? {
        response.clear();
        output.read_to_end(&mut response)?;
        if !response.is_empty() {
            let mut stdout = io::stdout().lock();
            stdout.write_all(String::from_utf8_lossy(&response).as_bytes())?;
            stdout.flush()?;
        }
        if !crate::runtime::input_ready(&input, Duration::from_millis(100))? {
            continue;
        }
        let bytes = input.fill_buf()?;
        if bytes.is_empty() {
            if !pending.is_empty() {
                relay_input(team, member, name, &pending)?;
            }
            return Ok(());
        }
        let count = bytes.len();
        for part in bytes.split_inclusive(|&byte| byte == b'\n') {
            pending.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if !relay_input(team, member, name, &pending)? {
                    return Ok(());
                }
                pending.clear();
            }
        }
        input.consume(count);
    }
    Ok(())
}

fn relay_input(team: &Path, member: &str, name: &str, line: &[u8]) -> io::Result<bool> {
    let line = std::str::from_utf8(line).map_err(io::Error::other)?;
    let line = line
        .strip_suffix('\n')
        .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
    if line.trim() == "/exit" {
        return Ok(false);
    }
    if !line.trim().is_empty()
        && let Err(error) = crate::background_tasks::write_pane_message(team, member, name, line)
    {
        eprintln!("Cannot send message to {}: {error}", tui::safe_text(name));
    }
    Ok(true)
}

fn same_endpoint(endpoint: &Path, identity: &fs::Metadata) -> io::Result<bool> {
    match endpoint.symlink_metadata() {
        Ok(current) => {
            Ok(current.is_dir()
                && (current.dev(), current.ino()) == (identity.dev(), identity.ino()))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn pane_is_live(endpoint: &Path, identity: &fs::Metadata) -> io::Result<bool> {
    if !same_endpoint(endpoint, identity)? {
        return Ok(false);
    }
    let path = endpoint.join("run-owner");
    let Some(data) = settings::read_personal_file(&path, endpoint)? else {
        return Ok(true);
    };
    let record = serde_json::from_slice(&data)?;
    let Some(owner) = background_sessions::open_recorded_child_lock(&record)? else {
        return Ok(false);
    };
    match FileLock::try_exclusive(owner) {
        Ok(_owner) => Ok(settings::read_personal_file(&path, endpoint)?.as_deref() != Some(&data)),
        Err(LockError::Held(_)) => Ok(true),
        Err(LockError::Failed(error)) => Err(error),
    }
}

fn client_directory(team: &Path, member_id: &str) -> io::Result<PathBuf> {
    let expected = team.join("panes").join(member_id);
    settings::private_directory(&expected)?
        .filter(|path| path == &expected)
        .ok_or_else(|| io::Error::other("The teammate pane directory must be private"))
}

fn client_name(endpoint: &Path) -> io::Result<String> {
    let name = settings::read_personal_file(&endpoint.join("name"), endpoint)?
        .ok_or_else(|| io::Error::other("The teammate name is missing"))?;
    String::from_utf8(name).map_err(io::Error::other)
}

fn open_output(path: &Path, append: bool) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() || before.nlink() != 1 || before.mode() & 0o077 != 0 {
        return Err(io::Error::other(
            "Expected a private teammate pane output file",
        ));
    }
    let output = OpenOptions::new().read(true).append(append).open(path)?;
    let after = output.metadata()?;
    if before.dev() != after.dev() || before.ino() != after.ino() {
        return Err(io::Error::other("The teammate pane output file changed"));
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_uses_the_host_terminal_and_explicit_modes_take_precedence() {
        assert_eq!(Mode::Auto.resolve(false, false), Mode::InProcess);
        assert_eq!(Mode::Auto.resolve(true, true), Mode::Tmux);
        assert_eq!(Mode::Auto.resolve(false, true), Mode::Iterm2);
        assert_eq!(Mode::InProcess.resolve(true, true), Mode::InProcess);
        assert_eq!(Mode::Tmux.resolve(false, true), Mode::Tmux);
        assert_eq!(Mode::Iterm2.resolve(true, false), Mode::Iterm2);
    }

    #[test]
    fn carrying_a_tmux_pane_keeps_its_output_until_the_new_owner_closes_it() {
        let home = noa_code_tools::tempdir().unwrap();
        let team = home.path().canonicalize().unwrap();
        let tmux = team.join("tmux");
        noa_code_tools::subprocess::write_executable(
            &tmux,
            r#"#!/bin/sh
case "$1" in
  has-session) exit 1 ;;
  new-session) printf '%%42\n' ;;
  kill-pane) printf '%s\n' "$@" >> "${0%/*}/closed-pane" ;;
esac
"#,
        )
        .unwrap();
        let session = "12345678-0000-0000-0000-000000000001";
        let member = "12345678-0000-0000-0000-000000000005";
        let endpoint = team.join("panes").join(member);
        let pane = Pane::open_tmux(
            &tmux,
            Path::new("/programs/noa-code"),
            None,
            "noa-team-12345678-0000-0000-0000-000000000001",
            (&team, member, "reviewer", &team),
        )
        .unwrap();
        assert!(!pane.ready_for_handoff());
        crate::sessions::write_private(&endpoint.join("ready"), "").unwrap();
        assert!(pane.ready_for_handoff());
        pane.write_response("Before the move").unwrap();
        let record = pane.carry().record();
        pane.release();
        assert!(!team.join("closed-pane").exists());
        let mut received = CarriedPane::from_record(&record)
            .unwrap()
            .claim(&team, session, member, "reviewer")
            .unwrap();
        received.program = tmux;
        assert_eq!(received.tmux_id(), Some("%42"));
        assert_eq!(
            received.attach_session(),
            Some("noa-team-12345678-0000-0000-0000-000000000001")
        );
        received.write_response("After the move").unwrap();
        assert_eq!(
            fs::read_to_string(endpoint.join("output")).unwrap(),
            "\nBefore the move\n\nAfter the move\n"
        );
        drop(received);
        assert!(!endpoint.exists());
        assert_eq!(
            fs::read_to_string(team.join("closed-pane")).unwrap(),
            "kill-pane\n-t\n%42\n"
        );
    }

    #[test]
    fn tmux_launches_a_pane_client_and_closes_only_the_returned_id() {
        let work = noa_code_tools::tempdir().unwrap();
        let team = work.path().canonicalize().unwrap();
        let tmux = team.join("tmux");
        noa_code_tools::subprocess::write_executable(
            &tmux,
            r#"#!/bin/sh
log="${0%/*}/calls"
printf '%s\n' "$@" >> "$log"
case "$1" in
    has-session) exit 1 ;;
    new-session | split-window) printf '%%42\n' ;;
esac
"#,
        )
        .unwrap();
        let executable = Path::new("/programs/noa code");
        let member = "12345678-0000-0000-0000-000000000005";
        let endpoint = team.join("panes").join(member);
        let pane = Pane::open_tmux(
            &tmux,
            executable,
            None,
            "noa-team-12345678",
            (&team, member, "reviewer;$(printf unsafe)", &team),
        )
        .unwrap();
        assert_eq!(pane.tmux_id(), Some("%42"));
        assert_eq!(pane.attach_session(), Some("noa-team-12345678"));
        pane.write_response("Result\x1b[31m").unwrap();
        assert_eq!(
            fs::read_to_string(endpoint.join("output")).unwrap(),
            "\nResult[31m\n"
        );
        assert_eq!(
            fs::read_to_string(endpoint.join("name")).unwrap(),
            "reviewer;$(printf unsafe)"
        );
        drop(pane);
        assert!(!endpoint.exists());

        let pane = Pane::open_tmux(
            &tmux,
            executable,
            Some("%23"),
            "noa-team-12345678",
            (&team, member, "reviewer", &team),
        )
        .unwrap();
        assert!(pane.attach_session().is_none());
        drop(pane);
        assert_eq!(
            fs::read_to_string(team.join("calls")).unwrap(),
            format!(
                "has-session\n-t\n=noa-team-12345678\nnew-session\n-d\n-s\nnoa-team-12345678\n-P\n-F\n#{{pane_id}}\n/programs/noa code\nteam-pane\n{}\n{member}\nkill-pane\n-t\n%42\nsplit-window\n-d\n-t\n%23\n-P\n-F\n#{{pane_id}}\n/programs/noa code\nteam-pane\n{}\n{member}\nkill-pane\n-t\n%42\n",
                team.display(),
                team.display()
            )
        );
    }

    #[test]
    fn iterm2_reports_automation_denial_as_a_setup_question_and_cleans_the_pane() {
        let work = noa_code_tools::tempdir().unwrap();
        let team = work.path();
        let osascript = team.join("osascript");
        noa_code_tools::subprocess::write_executable(
            &osascript,
            "#!/bin/sh\nprintf '%s\\n' 'Not authorized to send Apple events to iTerm2. (-1743)' >&2\nexit 1\n",
        )
        .unwrap();
        let member = "12345678-0000-0000-0000-000000000005";
        let endpoint = team.join("panes").join(member);
        let error = Pane::open_iterm2(
            &osascript,
            Path::new("/programs/noa-code"),
            "AB123456-0000-0000-0000-000000000001",
            (team, member, "reviewer", team),
        )
        .err()
        .unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            SetupNeeded::from_error(&error),
            Some(SetupNeeded::ItermAutomationDenied)
        );
        assert!(!endpoint.exists());
    }

    #[test]
    fn iterm2_launches_the_client_in_the_split_and_closes_only_the_new_session() {
        let work = noa_code_tools::tempdir().unwrap();
        let root = work.path().canonicalize().unwrap();
        let team = root.join("team state 'quoted' $(false)");
        fs::create_dir(&team).unwrap();
        let executable = root.join("noa code 'quoted' $(false)");
        noa_code_tools::subprocess::write_executable(
            &executable,
            "#!/bin/sh\nprintf '%s\\n' \"$PWD\" \"$@\" > \"${0%/*}/client\"\n",
        )
        .unwrap();
        let osascript = root.join("osascript");
        noa_code_tools::subprocess::write_executable(
            &osascript,
            r#"#!/bin/sh
set -eu
test "$1" = -e
printf '%s\n' "$3" "$4" >> "${0%/*}/calls"
if [ "$3" = split ]; then
    /bin/sh -c "$5"
    cat "${0%/*}/split-id"
fi
"#,
        )
        .unwrap();
        let parent = "AB123456-0000-0000-0000-000000000001";
        let child = "AB123456-0000-0000-0000-000000000002";
        let member = "12345678-0000-0000-0000-000000000005";
        let split_id = root.join("split-id");
        let endpoint = team.join("panes").join(member);
        fs::write(&split_id, child).unwrap();
        let pane = Pane::open_iterm2(
            &osascript,
            &executable,
            parent,
            (&team, member, "reviewer", &team),
        )
        .unwrap();
        assert_eq!(pane.iterm_id(), Some(child));
        assert!(pane.tmux_id().is_none());
        assert!(pane.attach_session().is_none());
        assert_eq!(
            fs::read_to_string(root.join("client")).unwrap(),
            format!(
                "{}\nteam-pane\n{}\n{member}\n",
                team.display(),
                team.display()
            )
        );
        drop(pane);
        assert!(!endpoint.exists());

        fs::write(&split_id, parent.to_ascii_lowercase()).unwrap();
        let error = Pane::open_iterm2(
            &osascript,
            &executable,
            parent,
            (&team, member, "reviewer", &team),
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "iTerm2 returned an invalid new pane ID");
        assert!(!endpoint.exists());
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap(),
            format!("split\n{parent}\nclose\n{child}\nsplit\n{parent}\n")
        );
    }
}
