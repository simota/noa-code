use std::io::{self};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use noa_code_core::ToolOutput;
use serde::Deserialize;

use super::default_bash_max_output_chars;
use super::run::run_bash_local;
use crate::{PermissionMode, ProtectedPaths, bash_read, hooks, sandbox};

pub(crate) fn reports_permission_denial(output: &str) -> bool {
    !output.lines().any(|line| line.starts_with("sandbox-exec:"))
        && [
            "Operation not permitted",
            "Permission denied",
            "PermissionDenied",
        ]
        .iter()
        .any(|message| output.contains(message))
}

pub(super) struct BashLaunch<'a> {
    pub(super) workspace: &'a Path,
    pub(super) cwd: &'a Path,
    pub(super) environment: &'a [(String, String)],
    pub(super) peer_socket: &'a hooks::PeerSocketEnvironment,
    pub(super) session_id: Option<&'a str>,
    pub(super) claude_pid: u32,
    pub(super) startup: &'a [u8],
    pub(super) track_directory: bool,
    pub(super) observed: Option<PathBuf>,
    pub(super) view: Option<&'a bash_read::ViewOutput>,
    pub(super) viewed_text: bool,
    pub(super) policy: sandbox::BashPolicy,
    pub(super) max_output_chars: usize,
    pub(super) shell: Option<PathBuf>,
    pub(super) shell_prefix: Option<String>,
    pub(super) env_scrub: bool,
}

#[derive(Deserialize, serde::Serialize)]
pub struct BashProcess {
    script: String,
    timeout: Duration,
    mode: PermissionMode,
    protected: Vec<PathBuf>,
    directories: Vec<BashDirectory>,
    workspace: BashDirectory,
    cwd: BashDirectory,
    environment: Vec<(String, String)>,
    #[serde(skip)]
    peer_socket: hooks::PeerSocketEnvironment,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    claude_pid: u32,
    startup: Vec<u8>,
    #[serde(default)]
    separate_streams: bool,
    #[serde(default)]
    track_directory: bool,
    #[serde(default)]
    view: Option<bash_read::ViewOutput>,
    #[serde(default)]
    policy: sandbox::BashPolicy,
    #[serde(default = "default_bash_max_output_chars")]
    max_output_chars: usize,
    #[serde(default)]
    shell: Option<PathBuf>,
    #[serde(default)]
    shell_prefix: Option<String>,
    #[serde(default)]
    env_scrub: bool,
}

pub struct BashProcessResult {
    pub output: ToolOutput,
    pub directory: Option<PathBuf>,
    pub viewed_text: bool,
}

impl From<ToolOutput> for BashProcessResult {
    fn from(output: ToolOutput) -> Self {
        Self {
            output,
            directory: None,
            viewed_text: false,
        }
    }
}

#[derive(Deserialize, serde::Serialize)]
struct BashDirectory {
    path: PathBuf,
    device: u64,
    inode: u64,
}

impl BashDirectory {
    fn open(path: &Path) -> io::Result<Self> {
        let meta = path.metadata()?;
        if !meta.is_dir() {
            return Err(io::Error::other("Bash directory must be a directory"));
        }
        Ok(Self {
            path: path.to_owned(),
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    fn unchanged(&self) -> bool {
        self.path.metadata().is_ok_and(|meta| {
            meta.is_dir() && meta.dev() == self.device && meta.ino() == self.inode
        })
    }
}

impl BashProcess {
    pub(super) fn prepare(
        script: &str,
        timeout: Duration,
        mode: PermissionMode,
        protected: &ProtectedPaths,
        directories: &[PathBuf],
        launch: &BashLaunch<'_>,
    ) -> io::Result<Self> {
        Ok(Self {
            script: script.to_owned(),
            timeout,
            mode,
            protected: protected.0.to_vec(),
            directories: directories
                .iter()
                .map(|path| BashDirectory::open(path))
                .collect::<io::Result<_>>()?,
            workspace: BashDirectory::open(launch.workspace)?,
            cwd: BashDirectory::open(launch.cwd)?,
            environment: launch.environment.to_vec(),
            peer_socket: launch.peer_socket.clone(),
            session_id: launch.session_id.map(str::to_owned),
            claude_pid: launch.claude_pid,
            startup: launch.startup.to_vec(),
            separate_streams: hooks::shell_output()
                .as_ref()
                .is_some_and(hooks::ShellOutput::separate_streams),
            track_directory: launch.track_directory,
            view: launch.view.cloned(),
            policy: launch.policy.clone(),
            max_output_chars: launch.max_output_chars,
            shell: launch.shell.clone(),
            shell_prefix: launch.shell_prefix.clone(),
            env_scrub: launch.env_scrub,
        })
    }

    pub fn separate_streams(&self) -> bool {
        self.separate_streams
    }

    pub fn configure_worker_environment(&self, command: &mut tokio::process::Command) {
        self.peer_socket.apply(command);
    }

    pub fn with_worker_environment(mut self) -> Self {
        self.peer_socket = hooks::PeerSocketEnvironment::inherited();
        self
    }

    pub async fn run(self) -> BashProcessResult {
        if !self.workspace.unchanged()
            || !self.cwd.unchanged()
            || self.directories.iter().any(|path| !path.unchanged())
        {
            return ToolOutput::error("A Bash directory changed after approval.").into();
        }
        let directories: Vec<_> = self
            .directories
            .into_iter()
            .map(|directory| directory.path)
            .collect();
        let mut launch = BashLaunch {
            workspace: &self.workspace.path,
            cwd: &self.cwd.path,
            environment: &self.environment,
            peer_socket: &self.peer_socket,
            session_id: self.session_id.as_deref(),
            claude_pid: if self.claude_pid != 0 {
                self.claude_pid
            } else {
                std::process::id()
            },
            startup: &self.startup,
            track_directory: self.track_directory,
            observed: None,
            view: self.view.as_ref(),
            viewed_text: false,
            policy: self.policy,
            max_output_chars: self.max_output_chars,
            shell: self.shell,
            shell_prefix: self.shell_prefix,
            env_scrub: self.env_scrub,
        };
        let output = run_bash_local(
            &self.script,
            self.timeout,
            self.mode,
            &ProtectedPaths(self.protected.into()),
            &directories,
            &mut launch,
        )
        .await;
        BashProcessResult {
            output,
            directory: launch.observed,
            viewed_text: launch.viewed_text,
        }
    }
}

pub struct ChildGroup(pub(crate) Option<i32>);

impl ChildGroup {
    pub fn for_child(child: &tokio::process::Child) -> Self {
        Self(child.id().map(|pid| pid as i32))
    }
}

impl Drop for ChildGroup {
    fn drop(&mut self) {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        const SIGKILL: i32 = 9;
        if let Some(pid) = self.0 {
            unsafe { kill(-pid, SIGKILL) };
        }
    }
}
