use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use tempfile::NamedTempFile;
use tokio::process::Command;

use crate::LocalPlugin;

pub const SHELL_ENV_FILE: &str = "CLAUDE_ENV_FILE";
const MAX_SHELL_ENV_BYTES: usize = 2 * 1024 * 1024;

const MESSAGING_SOCKET: &str = "CLAUDE_CODE_MESSAGING_SOCKET";
const MESSAGING_TOKEN: &str = "CLAUDE_CODE_MESSAGING_TOKEN";

#[derive(PartialEq, Eq)]
pub struct PeerSocket {
    path: PathBuf,
    token: String,
}

impl PeerSocket {
    pub fn new(path: PathBuf, token: String) -> Self {
        Self { path, token }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn matches_token(&self, token: &str) -> bool {
        let expected = self.token.as_bytes();
        let supplied = token.as_bytes();
        expected.len() == supplied.len()
            && expected
                .iter()
                .zip(supplied)
                .fold(0, |difference, (a, b)| difference | (a ^ b))
                == 0
    }
}

impl fmt::Debug for PeerSocket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PeerSocket")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerSocketEnvironment(Arc<OnceLock<Arc<PeerSocket>>>);

impl PeerSocketEnvironment {
    pub fn bind(&self, socket: Arc<PeerSocket>) {
        let _ = self.0.set(socket);
    }

    pub(crate) fn inherited() -> Self {
        let environment = Self::default();
        if let (Some(path), Ok(token)) = (
            std::env::var_os(MESSAGING_SOCKET),
            std::env::var(MESSAGING_TOKEN),
        ) {
            environment.bind(Arc::new(PeerSocket::new(path.into(), token)));
        }
        environment
    }

    pub(crate) fn apply(&self, command: &mut Command) {
        if let Some(socket) = self.0.get() {
            command
                .env(MESSAGING_SOCKET, socket.path())
                .env(MESSAGING_TOKEN, &socket.token);
        } else {
            command
                .env_remove(MESSAGING_SOCKET)
                .env_remove(MESSAGING_TOKEN);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SessionIdEnvironment(Arc<Mutex<Option<String>>>);

impl SessionIdEnvironment {
    pub fn set(&self, id: Option<&str>) {
        *self.0.lock().expect("session id environment") =
            id.filter(|id| !id.is_empty()).map(str::to_owned);
    }

    pub fn current(&self) -> Option<String> {
        self.0.lock().expect("session id environment").clone()
    }
}

#[derive(Clone, Default)]
pub struct ShellEnvironment(
    Arc<Mutex<ShellEnvironmentState>>,
    PeerSocketEnvironment,
    SessionIdEnvironment,
);

#[derive(Default)]
struct ShellEnvironmentState {
    generation: u64,
    directory_generation: u64,
    next_hook: usize,
    base: Vec<u8>,
    fragments: BTreeMap<usize, (ShellEnvironmentScope, Vec<u8>)>,
    plugin_bins: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShellEnvironmentScope {
    Session,
    Directory,
}

pub struct HookEnvironmentFile {
    environment: ShellEnvironment,
    generation: u64,
    directory_generation: u64,
    scope: ShellEnvironmentScope,
    index: usize,
    pub(super) file: NamedTempFile,
}

impl ShellEnvironment {
    pub fn peer_socket(&self) -> &PeerSocketEnvironment {
        &self.1
    }

    pub fn session_id(&self) -> &SessionIdEnvironment {
        &self.2
    }

    pub fn is_empty(&self) -> bool {
        let state = self.0.lock().expect("shell environment");
        state.base.is_empty()
            && state
                .fragments
                .values()
                .all(|(_, fragment)| fragment.is_empty())
    }

    pub fn load_base(&self, path: &Path) -> io::Result<()> {
        if !path.metadata()?.is_file() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        let script = read_shell_script(File::open(path)?)?;
        self.0.lock().expect("shell environment").base = script;
        Ok(())
    }

    pub fn reset(&self) {
        let mut state = self.0.lock().expect("shell environment");
        state.generation = state.generation.wrapping_add(1);
        state.next_hook = 0;
        state.fragments.clear();
    }

    pub fn change_directory(&self) {
        let mut state = self.0.lock().expect("shell environment");
        state.directory_generation = state.directory_generation.wrapping_add(1);
        state
            .fragments
            .retain(|_, (scope, _)| *scope == ShellEnvironmentScope::Session);
    }

    pub fn set_plugin_bins(&self, plugins: &[LocalPlugin]) {
        let paths = plugins
            .iter()
            .filter_map(|plugin| plugin.bin_path().map(Path::to_owned))
            .collect();
        self.0.lock().expect("shell environment").plugin_bins = paths;
    }

    pub(crate) fn startup(&self) -> (Vec<u8>, Vec<PathBuf>) {
        let state = self.0.lock().expect("shell environment");
        let mut script = state.base.clone();
        for (_, fragment) in state.fragments.values() {
            script.extend_from_slice(fragment);
        }
        (script, state.plugin_bins.clone())
    }
}

impl HookEnvironmentFile {
    pub(super) fn new(
        environment: &ShellEnvironment,
        scope: ShellEnvironmentScope,
    ) -> io::Result<Self> {
        let file = NamedTempFile::new()?;
        let mut state = environment.0.lock().expect("shell environment");
        let index = state.next_hook;
        state.next_hook += 1;
        Ok(Self {
            environment: environment.clone(),
            generation: state.generation,
            directory_generation: state.directory_generation,
            scope,
            index,
            file,
        })
    }

    pub(super) fn record(mut self) -> io::Result<()> {
        let script = read_shell_script(self.file.as_file_mut())?;
        if script.is_empty() {
            return Ok(());
        }
        let mut state = self.environment.0.lock().expect("shell environment");
        if state.generation == self.generation
            && (self.scope == ShellEnvironmentScope::Session
                || state.directory_generation == self.directory_generation)
        {
            let size = state.base.len()
                + state
                    .fragments
                    .values()
                    .map(|(_, script)| script.len())
                    .sum::<usize>();
            if size + script.len() > MAX_SHELL_ENV_BYTES {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "shell environment is too large",
                ));
            }
            state.fragments.insert(self.index, (self.scope, script));
        }
        Ok(())
    }
}

fn read_shell_script(file: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(MAX_SHELL_ENV_BYTES as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() == MAX_SHELL_ENV_BYTES {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "shell environment is too large",
        ));
    }
    if !bytes.is_empty() && bytes.last() != Some(&b'\n') {
        bytes.push(b'\n');
    }
    Ok(bytes)
}
