use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};

pub(crate) fn git(cwd: &Path) -> Command {
    let mut command = noa_code_core::credential_free_command("git");
    command.current_dir(cwd).stdin(Stdio::null());
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ] {
        command.env_remove(key);
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-optional-locks",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "protocol.allow=never",
            "-c",
            "submodule.recurse=false",
        ]);
    command
}

pub(super) fn success(output: Output) -> io::Result<Vec<u8>> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        let error = String::from_utf8_lossy(&output.stderr);
        Err(io::Error::other(if error.trim().is_empty() {
            format!("Git exited with {}", output.status)
        } else {
            error.trim().to_owned()
        }))
    }
}

pub(crate) fn current_branch(cwd: &Path) -> Option<String> {
    let bytes = success(
        git(cwd)
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .output()
            .ok()?,
    )
    .ok()?;
    let reference = std::str::from_utf8(&bytes).ok()?.strip_suffix('\n')?;
    reference.strip_prefix("refs/heads/").map(str::to_owned)
}

pub(crate) fn remote_host_and_path(remote: &str) -> Option<(String, String)> {
    if remote.contains(char::is_control) {
        return None;
    }
    if remote.contains("://") {
        let url = reqwest::Url::parse(remote).ok()?;
        if !matches!(url.scheme(), "http" | "https" | "ssh" | "git") {
            return None;
        }
        return Some((url.host_str()?.to_owned(), url.path().to_owned()));
    }
    let (authority, path) = remote
        .split_once("]:")
        .filter(|(authority, _)| {
            authority
                .rsplit('@')
                .next()
                .is_some_and(|host| host.starts_with('['))
        })
        .map(|(authority, path)| (&remote[..authority.len() + 1], path))
        .or_else(|| remote.split_once(':'))?;
    if authority.contains(['/', '\\', '?', '#'])
        || path.starts_with(['/', '\\']) && authority.len() == 1
    {
        return None;
    }
    let url = reqwest::Url::parse(&format!("ssh://{authority}")).ok()?;
    Some((url.host_str()?.to_ascii_lowercase(), path.to_owned()))
}
