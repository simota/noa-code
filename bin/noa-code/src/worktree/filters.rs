use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::process::{Command, Output};

use super::command::{git, success};

pub(crate) fn neutralize_checkout_filters(cwd: &Path, git_command: &mut Command) -> io::Result<()> {
    configure_checkout_filters(checkout_filter_query(cwd).output()?, git_command)
}

pub(super) fn checkout_filter_query(cwd: &Path) -> Command {
    let mut command = git(cwd);
    command.args([
        "config",
        "--includes",
        "--null",
        "--name-only",
        "--get-regexp",
        "^(filter\\.|includeif\\.)",
    ]);
    command
}

pub(super) fn configure_checkout_filters(
    output: Output,
    git_command: &mut Command,
) -> io::Result<()> {
    if output.status.code() == Some(1) && output.stdout.is_empty() && output.stderr.is_empty() {
        return Ok(());
    }
    let keys = success(output)?;
    let mut drivers = BTreeSet::new();
    for key in keys
        .strip_suffix(b"\0")
        .unwrap_or(&keys)
        .split(|byte| *byte == 0)
    {
        let key = std::str::from_utf8(key).map_err(io::Error::other)?;
        if key.starts_with("includeif.") {
            return Err(io::Error::other(
                "conditional Git config includes can change checkout filters",
            ));
        }
        let driver = key
            .strip_prefix("filter.")
            .and_then(|key| key.rsplit_once('.'))
            .map(|(driver, _)| driver)
            .filter(|driver| {
                !driver.is_empty() && !driver.contains('=') && !driver.chars().any(char::is_control)
            })
            .ok_or_else(|| io::Error::other("invalid Git checkout filter name"))?;
        drivers.insert(driver);
    }
    for driver in drivers {
        for (key, value) in [
            ("smudge", ""),
            ("process", ""),
            ("clean", ""),
            ("required", "false"),
        ] {
            git_command.args(["-c", &format!("filter.{driver}.{key}={value}")]);
        }
    }
    Ok(())
}
