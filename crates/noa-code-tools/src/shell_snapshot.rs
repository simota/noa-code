use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::sync::watch;

const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);

const HIDDEN_ENVIRONMENT: [&str; 11] = [
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "OPENAI_API_KEY",
    "TYPESAFE_API_KEY",
    "BASH_ENV",
    "ENV",
    crate::hooks::SHELL_ENV_FILE,
];

const BASH_PROBE: &str = r#"exec 9>"$2" || exit
. "$1" </dev/null >/dev/null 2>&1
{
builtin declare -f
builtin shopt -p
builtin set +o
builtin printf '%s\n' 'shopt -s expand_aliases'
builtin alias -p
} >&9"#;

const ZSH_PROBE: &str = r#"exec 9>"$2" || exit
. "$1" </dev/null >/dev/null 2>&1
{
builtin typeset -f
builtin setopt | while IFS= read -r option; do
builtin print -r -- "builtin setopt $option 2>/dev/null"
done
builtin alias -L
} >&9"#;

type Capture = watch::Receiver<Option<Arc<[u8]>>>;

#[derive(Clone)]
pub struct ShellSnapshot(Arc<Snapshot>);

struct Snapshot {
    home: PathBuf,
    capture: OnceLock<Capture>,
}

pub(crate) struct SnapshotShell {
    pub shell: Option<PathBuf>,
    pub environment: Vec<(String, String)>,
    pub env_scrub: bool,
}

impl ShellSnapshot {
    pub fn new(home: PathBuf) -> Self {
        Self(Arc::new(Snapshot {
            home,
            capture: OnceLock::new(),
        }))
    }

    pub(crate) fn start(&self, shell: SnapshotShell) -> Capture {
        self.0
            .capture
            .get_or_init(|| {
                let (sender, receiver) = watch::channel(None);
                let home = self.0.home.clone();
                tokio::spawn(async move {
                    let script = capture(&home, shell).await;
                    sender.send_replace(Some(script));
                });
                receiver
            })
            .clone()
    }

    pub(crate) async fn script(&self, shell: SnapshotShell) -> Arc<[u8]> {
        let mut capture = self.start(shell);
        capture
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|script| script.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn started(&self) -> bool {
        self.0.capture.get().is_some()
    }
}

pub(crate) fn is_zsh(shell: Option<&Path>) -> bool {
    shell
        .and_then(Path::file_name)
        .is_some_and(|name| name == "zsh")
}

async fn capture(home: &Path, shell: SnapshotShell) -> Arc<[u8]> {
    let zsh = is_zsh(shell.shell.as_deref());
    let startup = home.join(if zsh { ".zshrc" } else { ".bashrc" });
    if !startup.is_file() {
        return Arc::default();
    }
    let Ok(output) = tempfile::NamedTempFile::new_in(noa_code_core::internal_temp_dir()) else {
        return Arc::default();
    };
    let mut command =
        tokio::process::Command::new(shell.shell.as_deref().unwrap_or(Path::new("bash")));
    if shell.env_scrub {
        crate::subprocess::apply_env_scrub(&mut command);
    }
    command.envs(shell.environment);
    for name in HIDDEN_ENVIRONMENT {
        command.env_remove(name);
    }
    let child = command
        .arg("-c")
        .arg(if zsh { ZSH_PROBE } else { BASH_PROBE })
        .arg("noa-code-shell-snapshot")
        .arg(&startup)
        .arg(output.path())
        .env("CLAUDECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn();
    let Ok(mut child) = child else {
        return Arc::default();
    };
    let mut group = crate::ChildGroup::for_child(&child);
    if tokio::time::timeout(CAPTURE_TIMEOUT, child.wait())
        .await
        .is_err()
    {
        return Arc::default();
    }
    group.0 = None;
    std::fs::read(output.path()).map_or_else(|_| Arc::default(), Arc::from)
}
