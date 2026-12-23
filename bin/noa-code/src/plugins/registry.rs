use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use noa_code_tools::PermissionRules;
use serde_json::Value;

pub(crate) const SEED_DIR_FIELD: &str = "noaSeedDir";

pub(crate) fn seed_directories() -> Vec<PathBuf> {
    let Some(value) = std::env::var_os("CLAUDE_CODE_PLUGIN_SEED_DIR") else {
        return Vec::new();
    };
    std::env::split_paths(&value)
        .filter(|path| !path.as_os_str().is_empty())
        .filter_map(|path| {
            if path.is_absolute() {
                Some(path)
            } else if let Ok(relative) = path.strip_prefix("~") {
                std::env::home_dir().map(|home| home.join(relative))
            } else {
                Some(path)
            }
        })
        .collect()
}

pub fn environment_directories() -> Vec<PathBuf> {
    let Some(value) = std::env::var_os("CLAUDE_CODE_PLUGIN_DIRS") else {
        return Vec::new();
    };
    std::env::split_paths(&value)
        .filter_map(|path| {
            if path.is_absolute() {
                Some(path)
            } else {
                let relative = path.strip_prefix("~").ok()?;
                std::env::home_dir().map(|home| home.join(relative))
            }
        })
        .collect()
}

pub(crate) fn registry_root(config: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CODE_PLUGIN_CACHE_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| config.map(|config| config.join("plugins")))
}

pub(super) fn read_registry(
    root: &Path,
    name: &str,
    rules: &PermissionRules,
) -> Result<Option<Value>, String> {
    let file = root.join(name);
    if !rules.permits_context_file(&file) {
        return Err(format!("{name}: denied by Claude Code settings"));
    }
    match crate::settings::read_file(&file, Some(root)) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| format!("{name}: invalid registry data at line {}", error.line())),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(error) => Err(format!("{name}: {error}")),
    }
}
