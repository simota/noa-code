use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{managed_sessions, settings};
use noa_code_core::file_lock::FileLock;

const PROFILE: &str = "noa-code";
const SIGNED_IN: &str = "signed-in";

fn directory() -> io::Result<PathBuf> {
    Ok(managed_sessions::state_directory()?.join("claude-console"))
}

pub(crate) fn signed_in_directory() -> Option<PathBuf> {
    let directory = settings::private_directory(&directory().ok()?).ok()??;
    directory.join(SIGNED_IN).is_file().then_some(directory)
}

pub(crate) fn login(no_browser: bool, workspace: Option<&str>) -> io::Result<()> {
    let directory = directory()?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let directory = settings::private_directory(&directory)?
        .ok_or_else(|| io::Error::other("Claude Console requires a private profile directory"))?;
    let _lock = FileLock::try_exclusive(profile_lock(&directory)?)?;
    let mut command = command(&directory);
    command.args(["auth", "login", "--profile", PROFILE]);
    if no_browser {
        command.arg("--no-browser");
    }
    if let Some(workspace) = workspace {
        command.args(["--workspace-id", workspace]);
    }
    run(command)?;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join(SIGNED_IN))?;
    Ok(())
}

pub(crate) fn logout() -> io::Result<()> {
    let Some(directory) = settings::private_directory(&directory()?)? else {
        return Ok(());
    };
    let _lock = FileLock::try_exclusive(profile_lock(&directory)?)?;
    let mut command = command(&directory);
    command.args(["auth", "logout", "--profile", PROFILE]);
    run(command)?;
    match fs::remove_file(directory.join(SIGNED_IN)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn token_command(
    directory: &Path,
    external_profile: Option<&str>,
) -> io::Result<(Option<FileLock>, Command)> {
    let mut command = command(directory);
    let lock = if external_profile.is_some() {
        command.env("ANTHROPIC_BASE_URL", noa_code_anthropic::DEFAULT_BASE_URL);
        None
    } else {
        let lock = FileLock::try_shared(profile_lock(directory)?)?;
        if !directory.join(SIGNED_IN).is_file() {
            return Err(io::Error::other(
                "Run noa-code auth login --console to sign in",
            ));
        }
        Some(lock)
    };
    command.args([
        "auth",
        "print-credentials",
        "--profile",
        external_profile.unwrap_or(PROFILE),
        "--access-token",
    ]);
    Ok((lock, command))
}

pub(crate) fn status_field(profile: Option<&str>) -> (&'static str, String) {
    match profile {
        Some(name) => ("Profile", format!("{name} · Claude Console")),
        None => ("Auth token", "Claude Console (ant)".into()),
    }
}

fn profile_lock(directory: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(directory.join("operation.lock"))
}

fn command(directory: &Path) -> Command {
    let mut command = Command::new("ant");
    command
        .current_dir(directory)
        .env("ANTHROPIC_CONFIG_DIR", directory);
    for key in [
        "ANTHROPIC_API_KEY",
        "ANTHROPIC_AUTH_TOKEN",
        "ANTHROPIC_BASE_URL",
        "ANTHROPIC_CONSOLE_URL",
        "ANTHROPIC_CUSTOM_HEADERS",
        "ANTHROPIC_PROFILE",
        "ANTHROPIC_WORKSPACE_ID",
        "ANTHROPIC_FEDERATION_RULE_ID",
        "ANTHROPIC_ORGANIZATION_ID",
        "ANTHROPIC_SERVICE_ACCOUNT_ID",
        "ANTHROPIC_IDENTITY_TOKEN",
        "ANTHROPIC_IDENTITY_TOKEN_FILE",
        "ANTHROPIC_GOOGLE_CLOUD_PROJECT",
        "ANTHROPIC_GOOGLE_CLOUD_LOCATION",
        "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID",
        "ANTHROPIC_GOOGLE_CLOUD_BASE_URL",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ] {
        command.env_remove(key);
    }
    command
}

fn run(mut command: Command) -> io::Result<()> {
    let status = command.status().map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::other("Install the Claude Platform CLI (ant) to use Claude Console sign-in")
        } else {
            error
        }
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Claude Console CLI exited with {status}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_token_lock_lets_login_lock_while_a_forked_child_still_holds_it() {
        let directory = noa_code_tools::tempdir().unwrap();
        let directory = directory.path();
        fs::write(directory.join(SIGNED_IN), "").unwrap();
        let (lock, _) = token_command(directory, None).unwrap();
        assert!(lock.is_some());
        let child = crate::forked_child::ForkedChild::holding_descriptors();
        drop(lock);
        let locked = FileLock::try_exclusive(profile_lock(directory).unwrap());
        assert!(child.release().unwrap().success());
        locked.unwrap();
    }
}
