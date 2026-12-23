use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use noa_code_tools::{Approval, PermissionMode, PermissionRules};
use reqwest::Url;

mod connection;
mod context;
mod diff;
mod discovery;
mod editor_tool;
mod install;
mod picker;
mod selection;
mod startup;
mod state;
#[cfg(test)]
mod tests;
mod wire;

use discovery::{Candidate, candidates_with_validation};
use editor_tool::{notebook_available, valid_notebook_input};
use install::try_install_ide_extension;
pub(crate) use selection::{CarriedPrompt, PromptSelection, Selection, context_notice};
use startup::{Startup, startup_connection};
use state::{Connected, EditorState};

const DIAGNOSTICS: &str = "mcp__ide__getDiagnostics";
const EXECUTE_CODE: &str = "mcp__ide__executeCode";
const OPEN_DIFF: &str = "mcp__ide__openDiff";
const CLOSE_TAB: &str = "mcp__ide__close_tab";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_SELECTION_BYTES: usize = 64 * 1024;
const MAX_PENDING_MENTIONS: usize = 32;
const CONTEXT_START: &str = "<ide_context>\n";
const CONTEXT_END: &str = "\n</ide_context>";

pub(crate) fn command(prompt: &str) -> bool {
    prompt.trim() == "/ide"
}

pub(crate) async fn show(
    session: Option<&Session>,
    cwd: &Path,
    rich: bool,
    interactive: bool,
) -> String {
    match session {
        Some(session) => session.show(cwd, rich, interactive).await,
        None => "IDE integration is unavailable with the active settings.".into(),
    }
}

#[derive(Clone)]
pub(crate) struct Session {
    active: Arc<RwLock<Option<Connected>>>,
    config: Option<PathBuf>,
    policy: crate::mcp::ServerSettings,
    rules: Arc<PermissionRules>,
    mode: PermissionMode,
    approve: Approval,
    host_override: Option<String>,
    skip_valid_check: bool,
    auto_connect_ide: bool,
    auto_install_extension: bool,
}

impl Session {
    pub(crate) fn new(
        config: Option<&Path>,
        policy: &crate::mcp::ServerSettings,
        rules: Arc<PermissionRules>,
        mode: PermissionMode,
        approve: Approval,
    ) -> Self {
        Self {
            active: Arc::default(),
            config: config.map(Path::to_path_buf),
            policy: policy.clone(),
            rules,
            mode,
            approve,
            host_override: None,
            skip_valid_check: false,
            auto_connect_ide: false,
            auto_install_extension: true,
        }
    }

    pub(crate) fn with_options(
        mut self,
        host_override: Option<String>,
        skip_valid_check: bool,
        auto_connect_ide: bool,
        auto_install_extension: bool,
    ) -> Self {
        self.host_override = host_override;
        self.skip_valid_check = skip_valid_check;
        self.auto_connect_ide = auto_connect_ide;
        self.auto_install_extension = auto_install_extension;
        self
    }
}

pub(crate) fn status(session: Option<&Session>) -> String {
    match session.and_then(Session::active_editor) {
        Some((_, editor)) => format!("Connected to {editor}"),
        None => "Not connected".into(),
    }
}

fn diagnostic_uri(raw: &str, cwd: &Path, rules: &PermissionRules) -> Option<Url> {
    let path = if raw.starts_with("file:") {
        if raw.contains('\\') || raw.ends_with(' ') || raw.chars().any(char::is_control) {
            return None;
        }
        let uri = Url::parse(raw).ok()?;
        if uri.query().is_some() || uri.fragment().is_some() {
            return None;
        }
        uri.to_file_path().ok()?
    } else {
        PathBuf::from(raw)
    };
    let (_, requested) = rules.open_workspace_file(cwd, &path, &[]).ok()?;
    Url::from_file_path(requested).ok()
}
