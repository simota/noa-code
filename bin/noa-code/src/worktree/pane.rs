use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use clap::ValueEnum;
use noa_code_agent::SessionWorktree;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{managed_sessions, team_panes, tui};

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Mode {
    #[value(hide = true)]
    Auto,
    Classic,
}

pub(crate) enum Launcher {
    Tmux,
    Iterm(String),
}

impl Launcher {
    pub(crate) async fn check(mode: Mode) -> io::Result<Self> {
        if matches!(mode, Mode::Auto)
            && cfg!(target_os = "macos")
            && std::env::var_os("TERM_PROGRAM").is_some_and(|program| program == "iTerm.app")
            && let Ok(id) = std::env::var("ITERM_SESSION_ID")
            && let Some(id) = id.rsplit(':').next()
            && managed_sessions::parse_session_id(id).is_ok()
        {
            return Ok(Self::Iterm(id.to_owned()));
        }
        let status = checked_output(Command::new("tmux").arg("-V"), "checking tmux").await;
        match status {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(io::Error::new(
                io::ErrorKind::NotFound,
                "tmux is required for --tmux. Install tmux and retry.",
            )),
            result => {
                result?;
                Ok(Self::Tmux)
            }
        }
    }

    pub(crate) async fn open(
        self,
        checkout: &Path,
        custom: Option<(&SessionWorktree, &str)>,
    ) -> io::Result<()> {
        let command = pane_command(checkout, custom)?;
        match self {
            Self::Iterm(id) => {
                let mut shell = b"/bin/sh -c".to_vec();
                quote(&mut shell, &command);
                let command = String::from_utf8(shell).map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "iTerm2 requires UTF-8 arguments",
                    )
                })?;
                let mut iterm = Command::from(team_panes::iterm_command(
                    Path::new("/usr/bin/osascript"),
                    "split",
                    &id,
                ));
                checked_output(iterm.arg(command), "opening an iTerm2 worktree pane").await
            }
            Self::Tmux => {
                let mut shell = OsString::from("export CLAUDECODE=1 CLAUDE_CODE_CHILD_SESSION=0; ");
                shell.push(command);
                open_tmux(checkout, &shell).await
            }
        }
    }
}

pub(crate) fn decode_binding(input: &str) -> io::Result<(SessionWorktree, String)> {
    let document: Value = serde_json::from_str(input)?;
    let binding = SessionWorktree::decode(&document["worktree"])?;
    let id = document["session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("missing worktree hook session ID"))?;
    let id = managed_sessions::parse_session_id(id).map_err(io::Error::other)?;
    Ok((binding, id))
}

async fn open_tmux(checkout: &Path, command: &OsStr) -> io::Result<()> {
    let name = session_name(checkout);
    let target = format!("={name}");
    let cwd = tmux_directory(checkout);
    let inside = std::env::var_os("TMUX").is_some_and(|value| !value.is_empty());
    let mut create = Command::new("tmux");
    create
        .current_dir(checkout)
        .arg("new-session")
        .arg(if inside { "-d" } else { "-A" })
        .args(["-s", &name, "-c"])
        .arg(cwd)
        .args(["--", "/bin/sh", "-c"])
        .arg(command);
    if inside {
        if !has_session(&target).await? {
            let created = checked_output(&mut create, "creating a tmux worktree session").await;
            if let Err(error) = created
                && !has_session(&target).await?
            {
                return Err(error);
            }
        }
        checked_output(
            Command::new("tmux")
                .current_dir(checkout)
                .args(["switch-client", "-t", &target]),
            "switching to the tmux worktree session",
        )
        .await
    } else {
        let status = create.status().await?;
        check_status(status, "opening the tmux worktree session")
    }
}

fn session_name(checkout: &Path) -> String {
    let slug: String = checkout
        .file_name()
        .unwrap_or_else(|| OsStr::new("worktree"))
        .to_string_lossy()
        .chars()
        .take(40)
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '-'
            }
        })
        .collect();
    let mut hash = DefaultHasher::new();
    checkout.hash(&mut hash);
    format!("noa-{slug}-{:016x}", hash.finish())
}

fn tmux_directory(checkout: &Path) -> OsString {
    let mut directory = Vec::new();
    for byte in checkout.as_os_str().as_bytes() {
        directory.push(*byte);
        if *byte == b'#' {
            directory.push(b'#');
        }
    }
    directory.extend_from_slice(b"/.");
    OsString::from_vec(directory)
}

fn pane_command(checkout: &Path, custom: Option<(&SessionWorktree, &str)>) -> io::Result<OsString> {
    let mut shell = Vec::new();
    for variable in [
        "CLAUDE_CODE_SIMPLE",
        "CLAUDE_CODE_SAFE_MODE",
        "CLAUDE_CODE_RESTRICTED",
    ] {
        if std::env::var_os(variable).is_some_and(|value| value == "1") {
            shell.extend_from_slice(b"export ");
            shell.extend_from_slice(variable.as_bytes());
            shell.extend_from_slice(b"=1; ");
        }
    }
    shell.extend_from_slice(b"cd --");
    quote(&mut shell, std::env::current_dir()?.as_os_str());
    shell.extend_from_slice(b" && exec");
    quote(&mut shell, std::env::current_exe()?.as_os_str());
    shell.extend_from_slice(b" --worktree-pane-root");
    quote(&mut shell, checkout.as_os_str());
    if let Some((binding, id)) = custom {
        shell.extend_from_slice(b" --worktree-pane-binding");
        let data = json!({"worktree":binding.encode(),"session_id":id});
        quote(&mut shell, OsStr::new(&data.to_string()));
    }
    for arg in std::env::args_os().skip(1) {
        quote(&mut shell, &arg);
    }
    Ok(OsString::from_vec(shell))
}

fn quote(shell: &mut Vec<u8>, argument: &OsStr) {
    shell.extend_from_slice(b" '");
    for byte in argument.as_bytes() {
        if *byte == b'\'' {
            shell.extend_from_slice(b"'\\''");
        } else {
            shell.push(*byte);
        }
    }
    shell.push(b'\'');
}

async fn has_session(target: &str) -> io::Result<bool> {
    Ok(
        output(Command::new("tmux").args(["has-session", "-t", target]))
            .await?
            .status
            .success(),
    )
}

async fn output(command: &mut Command) -> io::Result<std::process::Output> {
    tokio::time::timeout(
        Duration::from_secs(15),
        command.stdin(Stdio::null()).kill_on_drop(true).output(),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "worktree pane command timed out"))?
}

async fn checked_output(command: &mut Command, operation: &str) -> io::Result<()> {
    let output = output(command).await?;
    if output.status.success() {
        return Ok(());
    }
    let detail = tui::safe_text(String::from_utf8_lossy(&output.stderr).trim());
    if detail.is_empty() {
        check_status(output.status, operation)
    } else {
        Err(io::Error::other(format!("{operation} failed: {detail}")))
    }
}

fn check_status(status: std::process::ExitStatus, operation: &str) -> io::Result<()> {
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{operation} failed ({status})")))
    }
}
