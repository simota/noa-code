use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use noa_code_agent::InstructionSources;
use serde_json::{Map, Value};

use super::inspect::{inspect_mcp, inspect_settings};
use super::label;
use crate::{mcp, settings, tui};

fn inspect_installation(
    cwd: &Path,
    user: Option<&Path>,
    sources: InstructionSources,
    explicit: Option<&OsStr>,
    managed: &Path,
    report: &mut Vec<String>,
    issues: &mut Vec<String>,
) {
    let skip_installation_checks = std::env::var("DISABLE_INSTALLATION_CHECKS")
        .ok()
        .as_deref()
        .is_some_and(|value| noa_code_core::env::switch(value) == Some(true))
        || settings::Settings::load_with_managed(
            cwd,
            user,
            sources,
            explicit.and_then(|value| settings::read_override(value).ok()),
            managed,
        )
        .is_ok_and(|loaded| loaded.installation_checks_disabled());
    match std::env::current_exe() {
        Ok(path) => {
            report.push(format!("Executable  {}", label(&path)));
            if !skip_installation_checks
                && let Some(directories) = std::env::var_os("PATH")
                && !std::env::split_paths(&directories).any(|dir| {
                    dir.join("noa-code")
                        .metadata()
                        .is_ok_and(|file| file.is_file() && file.permissions().mode() & 0o111 != 0)
                })
            {
                issues.push("Installation: noa-code is missing from PATH".into());
            }
        }
        Err(error) => {
            if !skip_installation_checks {
                issues.push(format!(
                    "Installation: cannot locate the executable: {error}"
                ));
            }
        }
    }
}

fn inspect_global_mcp(
    cwd: &Path,
    user: Option<&Path>,
    sources: InstructionSources,
    issues: &mut Vec<String>,
) {
    if (sources.user || sources.local)
        && let Some(path) = mcp::global_config(user)
        && let Some(config) = read_object(&path, None, true, issues)
    {
        let source = label(&path);
        if sources.user {
            inspect_mcp(&source, config.get("mcpServers"), issues);
        }
        if sources.local
            && let Some(cwd) = cwd.to_str()
        {
            let servers = config
                .get("projects")
                .and_then(|projects| projects.get(cwd))
                .and_then(|project| project.get("mcpServers"));
            inspect_mcp(&source, servers, issues);
        }
    }
}

pub(crate) fn report(
    cwd: &Path,
    user: Option<&Path>,
    sources: InstructionSources,
    explicit: Option<&OsStr>,
    managed: &Path,
) -> String {
    let mut report = vec![format!(
        "noa-code diagnostics ({})",
        env!("CARGO_PKG_VERSION")
    )];
    let mut issues = Vec::new();
    inspect_installation(
        cwd,
        user,
        sources,
        explicit,
        managed,
        &mut report,
        &mut issues,
    );
    report.push(format!(
        "Platform    {}-{}",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    report.push(format!("Workspace   {}", label(cwd)));
    if let Some(user) = user {
        report.push(format!("Config      {}", label(user)));
    }

    settings::inspect_file_layers(cwd, user, sources, |path, root| {
        let source = label(path);
        if let Some(value) = read_object(path, root, false, &mut issues) {
            inspect_settings(&source, &value, cwd, root, path.parent(), &mut issues);
        }
    });
    if let Some(explicit) = explicit {
        match settings::read_override(explicit) {
            Ok((argument, value)) => {
                let path = Path::new(&argument);
                if path.is_absolute() {
                    inspect_settings(&label(path), &value, cwd, None, path.parent(), &mut issues);
                } else {
                    inspect_settings("--settings", &value, cwd, None, None, &mut issues);
                }
            }
            Err(error) => issues.push(error),
        }
    }
    match settings::managed::layer_paths(managed) {
        Ok(paths) => {
            for path in paths {
                if let Some(value) = read_object(&path, None, true, &mut issues) {
                    inspect_settings(&label(&path), &value, cwd, None, Some(managed), &mut issues);
                }
            }
        }
        Err(error) => issues.push(format!(
            "Managed settings: {}",
            tui::safe_text(&error.to_string())
        )),
    }
    inspect_global_mcp(cwd, user, sources, &mut issues);
    if sources.project {
        let path = cwd.join(".mcp.json");
        if let Some(config) = read_object(&path, Some(cwd), false, &mut issues) {
            inspect_mcp(&label(&path), config.get("mcpServers"), &mut issues);
        }
    }

    report.push(String::new());
    if issues.is_empty() {
        report.push("No local configuration issues found.".into());
    } else {
        report.push(format!("Local diagnostic findings ({})", issues.len()));
        report.extend(issues.into_iter().map(|issue| format!("  {issue}")));
    }
    report.join("\n")
}

fn read_object(
    path: &Path,
    root: Option<&Path>,
    blank_ok: bool,
    issues: &mut Vec<String>,
) -> Option<Map<String, Value>> {
    let bytes = match settings::read_file(path, root) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            if std::fs::symlink_metadata(path).is_ok() {
                issues.push(format!("{}: broken configuration path", label(path)));
            }
            return None;
        }
        Err(error) => {
            issues.push(format!(
                "{}: cannot read configuration: {error}",
                label(path)
            ));
            return None;
        }
    };
    if blank_ok && bytes.iter().all(u8::is_ascii_whitespace) {
        return Some(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(object)) => return Some(object),
        Ok(_) => issues.push(format!(
            "{}: configuration must be a JSON object",
            label(path)
        )),
        Err(error) => issues.push(format!(
            "{}: invalid JSON at line {}, column {}",
            label(path),
            error.line(),
            error.column(),
        )),
    }
    None
}
