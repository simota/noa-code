use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

const CONFIG: &[(&str, &str)] = &[
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.askPass", ""),
    ("core.alternateRefsCommand", "false"),
    ("credential.helper", ""),
    ("protocol.ext.allow", "never"),
    ("submodule.recurse", "false"),
    ("log.showSignature", "false"),
    ("format.pretty", "medium"),
    ("mailmap.blob", ""),
    ("gc.auto", "0"),
    ("maintenance.auto", "false"),
    ("diff.autoRefreshIndex", "false"),
    ("help.autocorrect", "0"),
];

const HOOK_EVENTS: &[&str] = &[
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-prepare-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "post-index-change",
];

pub(super) async fn check_version(cwd: &Path) -> Result<(), String> {
    let mut command = Command::new("git");
    command
        .arg("--version")
        .current_dir(cwd)
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "Cannot determine Git version for plugin eval: {error}"
            ));
        }
    };
    let _group = noa_code_tools::ChildGroup::for_child(&child);
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .map_err(|_| "Cannot determine Git version for plugin eval: timed out".to_owned())?
        .map_err(|error| format!("Cannot determine Git version for plugin eval: {error}"))?;
    let version = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|text| text.strip_prefix("git version "))
        .and_then(|version| version.split_ascii_whitespace().next())
        .and_then(|version| {
            let mut parts = version.split('.');
            Some((
                parts.next()?.parse::<u32>().ok()?,
                parts.next()?.parse::<u32>().ok()?,
            ))
        })
        .ok_or("Cannot determine Git version for plugin eval from git --version")?;
    if version < (2, 31) {
        return Err(format!(
            "git {}.{} is too old for plugin eval. Install Git 2.31 or newer for GIT_CONFIG_COUNT, which disables Git hooks and helpers during eval runs.",
            version.0, version.1,
        ));
    }
    if !output.status.success() {
        return Err(format!(
            "Cannot determine Git version for plugin eval: {}",
            output.status
        ));
    }
    Ok(())
}

pub(super) fn configure_child(command: &mut Command) {
    command.envs([
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_ALLOW_PROTOCOL", ""),
        ("GIT_LFS_SKIP_SMUDGE", "1"),
        ("GIT_NO_LAZY_FETCH", "1"),
        ("GIT_NO_REPLACE_OBJECTS", "1"),
        ("GIT_PROXY_COMMAND", ""),
        ("GIT_SSH_COMMAND", "false"),
        ("GIT_TERMINAL_PROMPT", "0"),
    ]);
    command.env(
        "GIT_CONFIG_COUNT",
        (CONFIG.len() + HOOK_EVENTS.len()).to_string(),
    );
    for (index, (key, value)) in CONFIG.iter().enumerate() {
        command
            .env(format!("GIT_CONFIG_KEY_{index}"), key)
            .env(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    for (index, event) in (CONFIG.len()..).zip(HOOK_EVENTS) {
        command
            .env(
                format!("GIT_CONFIG_KEY_{index}"),
                format!("hook.{event}.enabled"),
            )
            .env(format!("GIT_CONFIG_VALUE_{index}"), "false");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn child_git_environment_disables_hooks_helpers_and_network() {
        let mut command = Command::new("git");
        command.env("GIT_CONFIG_COUNT", "0");
        configure_child(&mut command);
        let env: HashMap<_, _> = command
            .as_std()
            .get_envs()
            .map(|(key, value)| (key, value.unwrap()))
            .collect();
        let read = |key: &str| env[OsStr::new(key)].to_str().unwrap();
        let count = read("GIT_CONFIG_COUNT").parse::<usize>().unwrap();
        let mut config = HashMap::new();
        for index in 0..count {
            let key = read(&format!("GIT_CONFIG_KEY_{index}"));
            let value = read(&format!("GIT_CONFIG_VALUE_{index}"));
            assert!(config.insert(key, value).is_none());
        }
        assert_eq!(config["core.hooksPath"], "/dev/null");
        assert_eq!(config["core.fsmonitor"], "false");
        assert_eq!(config["credential.helper"], "");
        assert_eq!(config["hook.pre-commit.enabled"], "false");
        assert_eq!(config["hook.pre-push.enabled"], "false");
        assert_eq!(config["protocol.ext.allow"], "never");
        assert_eq!(read("GIT_CONFIG_NOSYSTEM"), "1");
        assert_eq!(read("GIT_ALLOW_PROTOCOL"), "");
        assert_eq!(read("GIT_TERMINAL_PROMPT"), "0");
    }
}
