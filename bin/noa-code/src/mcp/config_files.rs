use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;

use crate::settings::read_file;

static HOME_GLOBAL_CONFIG: OnceLock<Option<PathBuf>> = OnceLock::new();

pub(crate) fn place_global_config_in_home() {
    if std::env::var_os("CLAUDE_CONFIG_DIR").is_none_or(|path| path.is_empty()) {
        HOME_GLOBAL_CONFIG.get_or_init(|| std::env::home_dir().map(|dir| dir.join(".claude.json")));
    }
}

pub(crate) fn global_config(config_home: Option<&Path>) -> Option<PathBuf> {
    match HOME_GLOBAL_CONFIG.get() {
        Some(home) => home.clone(),
        None => config_home.map(|dir| dir.join(".claude.json")),
    }
}

pub(super) fn project_config_files(cwd: &Path) -> Vec<PathBuf> {
    let root = noa_code_tools::project_root(cwd);
    let automount = noa_code_core::env::automount_roots();
    cwd.ancestors()
        .take_while(|directory| directory.starts_with(root))
        .filter(|directory| !noa_code_core::env::is_automount_root(directory, cwd, &automount))
        .map(|directory| directory.join(".mcp.json"))
        .collect()
}

pub(super) fn report_cache_error(error: &io::Error) {
    eprintln!("noa-code: cannot update MCP discovery cache: {error}");
}

pub(super) fn config_file(path: &Path, root: Option<&Path>) -> Result<Option<Value>, String> {
    match read_file(path, root) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "invalid MCP configuration JSON".into()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(format!("cannot read MCP configuration: {error}")),
    }
}

pub(super) fn optional_config(path: &Path, root: Option<&Path>) -> Option<Value> {
    match config_file(path, root) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("noa-code: {error}");
            None
        }
    }
}
