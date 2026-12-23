use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use crate::{PermissionRules, plugin_monitors};

use super::manifest::{optional_configuration, read_configuration};

pub(super) fn theme_components(root: &Path, config: Option<&Value>) -> (Vec<PathBuf>, Vec<String>) {
    let Some(config) = config else {
        return (vec![root.join("themes")], Vec::new());
    };
    let entries = match config {
        Value::String(_) => std::slice::from_ref(config),
        Value::Array(entries) => entries.as_slice(),
        _ => {
            return (
                Vec::new(),
                vec!["themes must be a path or list of paths".into()],
            );
        }
    };
    let mut themes = Vec::new();
    let mut errors = Vec::new();
    for entry in entries {
        let Some(relative) = entry.as_str() else {
            errors.push("themes requires a plugin-relative path".into());
            continue;
        };
        match component_path(root, "themes", relative) {
            Ok(path) if path.is_dir() || path.extension().is_some_and(|ext| ext == "json") => {
                themes.push(path);
            }
            Ok(_) => errors.push(format!("invalid themes path: {relative}")),
            Err(error) => errors.push(format!("themes path {relative:?}: {error}")),
        }
    }
    (themes, errors)
}

pub(super) fn monitor_components(
    root: &Path,
    fields: &Map<String, Value>,
    rules: &PermissionRules,
) -> Result<Vec<plugin_monitors::Definition>, String> {
    let declaration = plugin_monitors::declarations(fields).last();
    if let Some((field, value)) = declaration.filter(|(_, value)| value.is_array()) {
        return plugin_monitors::parse(value).map_err(|issues| monitor_issues(field, issues));
    }
    let (path, contents) = match declaration {
        Some((_, value)) => {
            let relative = value.as_str().expect("validated monitor file path");
            let path = root.join(relative);
            let contents = component_path(root, "monitors", relative)
                .and_then(|path| read_configuration(root, &path, rules))
                .map(Some);
            (path, contents)
        }
        None => {
            let path = root.join(plugin_monitors::DEFAULT_FILE);
            let contents = optional_configuration(root, &path, rules);
            (path, contents)
        }
    };
    let load_error = |error: &dyn std::fmt::Display| {
        format!("monitors load failed from {}: {error}", path.display())
    };
    let Some(contents) = contents.map_err(|error| load_error(&error))? else {
        return Ok(Vec::new());
    };
    let value = serde_json::from_str(&contents).map_err(|error| load_error(&error))?;
    plugin_monitors::parse(&value).map_err(|issues| load_error(&monitor_issues("monitors", issues)))
}

pub(super) fn monitor_issues(field: &str, issues: Vec<plugin_monitors::Issue>) -> String {
    issues
        .into_iter()
        .map(|issue| format!("{field}{}: {}", issue.suffix, issue.message))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn paths(root: &Path, kind: &str, config: Option<&Value>) -> io::Result<Vec<PathBuf>> {
    let Some(config) = config else {
        return Ok(Vec::new());
    };
    let entries = match config {
        Value::String(_) => std::slice::from_ref(config),
        Value::Array(entries) => entries.as_slice(),
        _ => {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("{kind} must be a path or list of paths"),
            ));
        }
    };
    entries
        .iter()
        .map(|entry| {
            let relative = entry.as_str().ok_or_else(|| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("{kind} requires a plugin-relative path"),
                )
            })?;
            let path = component_path(root, kind, relative)?;
            if !path.is_dir()
                && (kind == "skills" || path.extension().is_none_or(|ext| ext != "md"))
            {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("invalid {kind} path: {}", path.display()),
                ));
            }
            Ok(path)
        })
        .collect()
}

pub(super) fn component_path(root: &Path, kind: &str, relative: &str) -> io::Result<PathBuf> {
    if !(relative.starts_with("./") || kind == "skills" && relative == ".") {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{kind} requires a plugin-relative path"),
        ));
    }
    if Path::new(relative)
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{kind} path escapes the plugin: {relative}"),
        ));
    }
    let path = root.join(relative);
    if !path.canonicalize()?.starts_with(root) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("{kind} path escapes the plugin: {}", path.display()),
        ));
    }
    Ok(path)
}
