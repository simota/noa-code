use std::io;
use std::path::{Component, Path};

use serde_json::{Map, Value};

use super::super::{FileReport, child_type};

pub(in crate::plugins::validate) fn path_values(value: Option<&Value>) -> Vec<(usize, &str)> {
    match value {
        Some(Value::String(path)) => vec![(0, path)],
        Some(Value::Array(values)) => values
            .iter()
            .enumerate()
            .filter_map(|(index, value)| Some((index, value.as_str()?)))
            .collect(),
        _ => vec![],
    }
}

pub(in crate::plugins::validate) fn relative(path: &str, allow_dot: bool) -> bool {
    (path.starts_with("./") || (allow_dot && path == "."))
        && !path.contains('\\')
        && !has_parent_component(path)
}

fn has_parent_component(path: &str) -> bool {
    Path::new(path)
        .components()
        .any(|part| part == Component::ParentDir)
}

pub(in crate::plugins::validate) fn theme_paths(
    fields: &Map<String, Value>,
) -> Option<(&'static str, &Value)> {
    fields
        .get("experimental")
        .and_then(|value| value.get("themes"))
        .map(|value| ("experimental.themes", value))
        .or_else(|| fields.get("themes").map(|value| ("themes", value)))
}

pub(super) fn path_list_schema(key: &str, value: &Value, report: &mut FileReport) {
    if !value.is_string()
        && !value
            .as_array()
            .is_some_and(|paths| paths.iter().all(Value::is_string))
    {
        report.error(key, "Invalid input");
        return;
    }
    for (index, path) in path_values(Some(value)) {
        if !path.starts_with("./") {
            let field = if value.is_array() {
                format!("{key}.{index}")
            } else {
                key.to_owned()
            };
            report.error(field, "Invalid string: must start with \"./\"");
        }
    }
}

pub(super) fn path_list_on_disk(
    root: &Path,
    key: &str,
    value: &Value,
    report: &mut FileReport,
) -> io::Result<()> {
    for (index, path) in path_values(Some(value)) {
        let field = if value.is_array() || key == "workflows" {
            format!("{key}[{index}]")
        } else {
            key.to_owned()
        };
        if has_parent_component(path) {
            report.error(field, parent_path_error(path));
        } else if !Path::new(path).is_absolute() {
            check_component_location(root, key, &field, path, report)?;
        }
    }
    Ok(())
}

pub(super) fn check_paths(
    root: &Path,
    key: &str,
    value: Option<&Value>,
    report: &mut FileReport,
) -> io::Result<()> {
    let Some(value) = value else { return Ok(()) };
    if key == "commands"
        && let Some(commands) = value.as_object()
    {
        for (name, entry) in commands {
            let key = format!("commands.{name}");
            let source = entry["source"].as_str();
            let content = entry["content"].as_str();
            match (source, content) {
                (Some(path), None) => {
                    check_path(root, "commands", &format!("{key}.source"), path, report)?
                }
                (None, Some(_)) => (),
                _ => report.error(key, "Specify exactly one string field, source or content"),
            }
        }
        return Ok(());
    }
    let inline = matches!(key, "mcpServers" | "hooks" | "lspServers");
    let valid = |value: &Value| value.is_string() || (inline && value.is_object());
    if !valid(value)
        && !value
            .as_array()
            .is_some_and(|values| values.iter().all(valid))
    {
        report.error(key, "Invalid input");
    }
    for (index, path) in path_values(Some(value)) {
        if key == "mcpServers" && path.starts_with("https://") {
            continue;
        }
        let field = if value.is_array() || matches!(key, "agents" | "hooks" | "skills") {
            format!("{key}[{index}]")
        } else {
            key.to_owned()
        };
        check_path(root, key, &field, path, report)?;
    }
    Ok(())
}

fn check_path(
    root: &Path,
    key: &str,
    field: &str,
    path: &str,
    report: &mut FileReport,
) -> io::Result<()> {
    if has_parent_component(path) {
        report.error(field, parent_path_error(path));
    } else if !relative(path, key == "skills") {
        report.error(field, "Invalid string: must start with \"./\"");
    } else {
        let extension_ok = match key {
            "agents" => path.ends_with(".md"),
            "hooks" | "lspServers" => path.ends_with(".json"),
            "mcpServers" => [".json", ".mcpb", ".dxt"]
                .iter()
                .any(|suffix| path.ends_with(suffix)),
            _ => true,
        };
        if !extension_ok {
            let suffix = if key == "agents" { ".md" } else { ".json" };
            report.error(field, format!("Invalid string: must end with {suffix:?}"));
        }
        check_component_location(root, key, field, path, report)?;
    }
    Ok(())
}

fn parent_path_error(path: &str) -> String {
    format!("Path contains \"..\" which could be a path traversal attempt: {path}")
}

fn check_component_location(
    root: &Path,
    key: &str,
    field: &str,
    path: &str,
    report: &mut FileReport,
) -> io::Result<()> {
    match child_type(root, Path::new(path))? {
        Some(typ) if typ.is_symlink() => report.error(
            field,
            format!("Path is a symbolic link and was not read: {path}"),
        ),
        Some(typ) if typ.is_file() && key == "skills" => report.error(
            field,
            format!(
                "Path is a file; skills entries must be directories containing SKILL.md: {path}"
            ),
        ),
        Some(typ) if typ.is_dir() && matches!(key, "monitors" | "experimental.monitors") => {
            report.error(
                field,
                format!("Path is a directory; monitors must point to a JSON file: {path}"),
            );
        }
        None => report.error(
            field,
            format!(
                "Path not found: {path}. The runtime loader will report this as a load failure."
            ),
        ),
        _ => {}
    }
    Ok(())
}
