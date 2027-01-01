use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

mod terminal_tab;
pub use terminal_tab::TerminalTab;

pub const APP: &str = "noa-code";
const DETAIL_MAX_CHARS: usize = 160;
static WORKER_TASK: OnceLock<String> = OnceLock::new();

fn in_pane() -> bool {
    ["NOA_BIN", "NOA_SURFACE_ID"]
        .iter()
        .all(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

pub fn set_worker_task(task: &str) {
    if in_pane() {
        WORKER_TASK.get_or_init(|| {
            task.trim()
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(64)
                .collect()
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState<'a> {
    Working(&'a str),
    Permission(&'a str),
    Question(&'a str),
    Done(&'a str),
    Error(&'a str),
    Idle,
}

pub fn osc7501(state: AgentState<'_>) -> String {
    worker_frame(state, None)
}

fn worker_frame(state: AgentState<'_>, task: Option<&str>) -> String {
    let (name, kind, detail) = match state {
        AgentState::Working(d) => ("working", None, d),
        AgentState::Permission(d) => ("blocked", Some("permission"), d),
        AgentState::Question(d) => ("blocked", None, d),
        AgentState::Done(d) => ("done", None, d),
        AgentState::Error(d) => ("error", None, d),
        AgentState::Idle => ("idle", None, ""),
    };
    let mut fields = format!("state={name}:app={APP}");
    if let Some(kind) = kind {
        fields.push_str(&format!(":kind={kind}"));
    }
    let prefix = task
        .filter(|task| !task.is_empty() && !detail.starts_with(task) && state != AgentState::Idle)
        .map(|task| format!("{task} · "))
        .unwrap_or_default();
    let detail: String = prefix
        .chars()
        .chain(detail.chars())
        .filter(|c| !c.is_control())
        .take(DETAIL_MAX_CHARS)
        .collect();
    if !detail.is_empty() {
        fields.push_str(&format!(":title={}", STANDARD.encode(detail)));
    }
    format!("\x1b]7501;{fields}\x1b\\")
}

pub struct Reporter {
    tty: Option<File>,
}

impl Reporter {
    pub fn from_env() -> Self {
        let tty = in_pane()
            .then(|| OpenOptions::new().write(true).open("/dev/tty").ok())
            .flatten();
        Self { tty }
    }

    pub fn report(&mut self, state: AgentState<'_>) {
        self.report_state(state, None);
    }

    pub fn report_with_background(&mut self, state: AgentState<'_>, active: bool) {
        self.report_state(state, Some(active));
    }

    fn report_state(&mut self, state: AgentState<'_>, active: Option<bool>) {
        let frame = self
            .tty
            .as_ref()
            .map(|_| worker_frame(state, WORKER_TASK.get().map(String::as_str)));
        if !TerminalTab::report(state, frame.as_deref(), active) {
            return;
        }
        if let (Some(tty), Some(frame)) = (self.tty.as_mut(), frame) {
            let sent = tty.write_all(frame.as_bytes()).and_then(|()| tty.flush());
            if sent.is_err() {
                self.tty = None;
            }
        }
    }
}

pub fn result_path() -> Option<PathBuf> {
    std::env::var_os("NOA_RESULT").map(PathBuf::from)
}

pub fn write_result(path: &Path, report: &str) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, report)
}

pub fn control_command() -> Option<Command> {
    if !in_pane() {
        return None;
    }
    Some(control_command_for(&std::env::var_os("NOA_BIN")?))
}

fn control_command_for(noa: &OsStr) -> Command {
    let mut command = Command::new(noa);
    command.arg("+ctl");
    noa_code_core::withhold_provider_credentials(&mut command);
    command
}

pub fn project_profile(cwd: &Path) -> Option<&'static str> {
    (cwd.join("scripts/verify.sh").is_file() && cwd.join("crates/noa-vt").is_dir())
        .then_some(include_str!("../profiles/noa.toml"))
}

pub struct WorkerFiles(tempfile::TempDir);

impl WorkerFiles {
    pub fn prepare(task: &str) -> io::Result<Self> {
        let files = Self(
            tempfile::Builder::new()
                .prefix("noa-code-")
                .permissions(std::fs::Permissions::from_mode(0o700))
                .tempdir_in("/tmp")?,
        );
        std::fs::write(files.task(), task)?;
        Ok(files)
    }

    pub fn task(&self) -> PathBuf {
        self.0.path().join("task")
    }

    pub fn credential_socket(&self) -> PathBuf {
        self.0.path().join("credentials")
    }

    pub fn timeline_post(&self) -> PathBuf {
        self.0.path().join("post.json")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_reports_keep_the_assignment_when_the_state_changes() {
        for (state, expected) in [
            (AgentState::Working("read"), "state=working"),
            (
                AgentState::Question("which?"),
                "state=blocked:app=noa-code:title=",
            ),
            (AgentState::Permission("bash"), "kind=permission"),
            (AgentState::Done("ok"), "state=done"),
            (AgentState::Error("failed"), "state=error"),
        ] {
            let frame = worker_frame(state, Some("調査"));
            assert!(frame.contains(expected));
            let encoded = frame
                .split_once(":title=")
                .unwrap()
                .1
                .trim_end_matches("\x1b\\");
            assert!(
                String::from_utf8(STANDARD.decode(encoded).unwrap())
                    .unwrap()
                    .starts_with("調査 · ")
            );
        }
        assert_eq!(
            worker_frame(AgentState::Idle, Some("調査")),
            osc7501(AgentState::Idle)
        );
    }

    #[test]
    fn noa_control_starts_without_any_provider_credential() {
        let command = control_command_for(OsStr::new("noa"));
        assert!(command.get_args().eq(["+ctl"]));
        for name in noa_code_core::PROVIDER_CREDENTIAL_ENV {
            assert!(
                command
                    .get_envs()
                    .any(|entry| entry == (OsStr::new(name), None)),
                "{name}"
            );
        }
    }

    #[test]
    fn working_report_matches_noa_program_status_format() {
        assert_eq!(
            osc7501(AgentState::Working("hi")),
            "\x1b]7501;state=working:app=noa-code:title=aGk=\x1b\\"
        );
    }

    #[test]
    fn permission_is_blocked_with_kind_and_idle_has_no_title() {
        assert_eq!(
            osc7501(AgentState::Permission("")),
            "\x1b]7501;state=blocked:app=noa-code:kind=permission\x1b\\"
        );
        assert_eq!(
            osc7501(AgentState::Idle),
            "\x1b]7501;state=idle:app=noa-code\x1b\\"
        );
    }

    #[test]
    fn question_reports_a_blocked_state_without_permission_kind() {
        assert_eq!(
            osc7501(AgentState::Question("Size?")),
            "\x1b]7501;state=blocked:app=noa-code:title=U2l6ZT8=\x1b\\"
        );
    }

    #[test]
    fn detail_drops_control_characters_and_is_bounded() {
        let long = format!("a\x07b{}", "x".repeat(300));
        let report = osc7501(AgentState::Done(&long));
        let title = report
            .split(":title=")
            .nth(1)
            .unwrap()
            .trim_end_matches("\x1b\\");
        let decoded = String::from_utf8(STANDARD.decode(title).unwrap()).unwrap();
        assert_eq!(decoded.chars().count(), DETAIL_MAX_CHARS);
        assert!(decoded.starts_with("abx"));
    }

    #[test]
    fn result_is_written_creating_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".noa/result-x.md");
        write_result(&path, "done").unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "done");
    }
}
