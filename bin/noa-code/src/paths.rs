use std::io;
use std::path::{Path, PathBuf};

use noa_code_agent::SavedSession;

use crate::tui;

pub(crate) fn working_directory(path: Option<&Path>) -> io::Result<PathBuf> {
    let cwd = path.map_or_else(std::env::current_dir, Path::canonicalize)?;
    if !cwd.metadata()?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!(
                "{} is not a directory",
                tui::safe_text(&cwd.to_string_lossy())
            ),
        ));
    }
    Ok(cwd)
}

pub(crate) fn missing_session_workspace(saved: &SavedSession) -> io::Result<bool> {
    let missing = |path: &Path| match path.symlink_metadata() {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    };
    if !missing(&saved.config.cwd)? {
        return Ok(false);
    }
    match &saved.context.worktree {
        Some(worktree) => missing(&worktree.root),
        None => Ok(true),
    }
}

pub(crate) fn claude_config_dir() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".claude")))
}

pub(crate) fn user_settings_path(config: &Path) -> PathBuf {
    if let Some(home) = std::env::home_dir()
        && config == home.join(".claude")
    {
        let path = home.join(".noa-code/settings.json");
        if !matches!(path.symlink_metadata(), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            return path;
        }
    }
    config.join("settings.json")
}
