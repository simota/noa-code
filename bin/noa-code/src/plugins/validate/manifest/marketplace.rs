use std::io;
use std::path::{Component, Path};

use serde_json::{Map, Value};

use super::super::{FileReport, Kind, PLUGIN, Reader, child_type};
use super::fields::{author, expected, known_plugin_field, name, unknown};
use super::{DIRECTORY_FIELDS, read};
use crate::plugins::{marketplace_plugin_path, renames};

pub(super) fn marketplace(
    reader: Reader<'_>,
    root: &Path,
    fields: &Map<String, Value>,
    report: &mut FileReport,
) -> io::Result<()> {
    name("name", fields.get("name"), report);
    if let Some(value) = fields.get("owner") {
        author(report, "owner", value);
    } else {
        expected(report, "owner", None, "object");
    }
    for key in fields.keys() {
        if !matches!(
            key.as_str(),
            "$schema"
                | "name"
                | "owner"
                | "plugins"
                | "metadata"
                | "version"
                | "description"
                | "allowCrossMarketplaceDependenciesOn"
                | "renames"
                | "forceRemoveDeletedPlugins"
        ) {
            unknown(report, key.to_owned(), key);
        }
    }
    if let Some(value) = fields.get("forceRemoveDeletedPlugins") {
        expected(report, "forceRemoveDeletedPlugins", Some(value), "boolean");
    }
    let Some(entries) = fields.get("plugins").and_then(Value::as_array) else {
        expected(report, "plugins", fields.get("plugins"), "array");
        return Ok(());
    };
    if let Some(mapping) = fields.get("renames") {
        if let Some(mapping) = mapping.as_object() {
            for (old, target) in mapping {
                let field = format!("renames.{old}");
                match target {
                    Value::String(target) if !renames::valid_target(target) => {
                        report.error(
                            field,
                            format!("target {target:?} is not a valid plugin name"),
                        );
                    }
                    Value::String(_) | Value::Null => {
                        if let Err(reason) = renames::resolve(mapping, entries, old) {
                            report.error(field, format!(
                                "chain does not resolve ({reason}) — target must be a name in plugins[], a key in renames, or null"
                            ));
                        }
                    }
                    _ => expected(report, &field, Some(target), "string"),
                }
            }
        } else {
            expected(report, "renames", Some(mapping), "object");
        }
    }
    let parent = fields
        .get("metadata")
        .and_then(|value| value["pluginRoot"].as_str());
    let mut local_manifests = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let field = format!("plugins[{index}]");
        let Some(object) = entry.as_object() else {
            expected(report, &field, Some(entry), "object");
            continue;
        };
        name(&format!("plugins.{index}.name"), entry.get("name"), report);
        for key in object.keys() {
            if !(known_plugin_field(key) && !DIRECTORY_FIELDS.contains(&key.as_str()))
                && !matches!(
                    key.as_str(),
                    "source" | "strict" | "category" | "tags" | "featured"
                )
            {
                unknown(report, format!("{field}.{key}"), key);
            }
        }
        match &entry["source"] {
            Value::String(path)
                if Path::new(path)
                    .components()
                    .any(|part| part == Component::ParentDir) =>
            {
                report.error(format!("{field}.source"), format!("Path contains \"..\": {path}. Resolve plugin sources relative to the marketplace root."));
            }
            Value::String(path) => match marketplace_plugin_path(path, parent) {
                Ok(path) => local_manifests.push((field, Path::new(path.as_ref()).join(PLUGIN))),
                Err(error) => report.error(format!("{field}.source"), error),
            },
            Value::Object(source) => remote_source(&field, source, report),
            _ => report.error(format!("plugins.{index}.source"), "Invalid input"),
        }
    }
    if report.errors.is_empty() {
        if entries.is_empty() {
            report.warn("plugins", "Marketplace has no plugins defined");
        }
        if fields
            .get("description")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
            && fields
                .get("metadata")
                .and_then(|value| value["description"].as_str())
                .is_none_or(str::is_empty)
        {
            report.warn("description", "No marketplace description provided");
        }
    }
    for (field, path) in local_manifests {
        if !child_type(root, &path)?.is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let file = root.join(&path);
        let plugin_root = file
            .parent()
            .and_then(Path::parent)
            .expect("manifest has plugin root");
        let (nested, _) = read(reader, plugin_root, &file, Some(Kind::Plugin))?;
        for item in nested.errors {
            report.error(format!("{field} plugin.json → {}", item.path), item.message);
        }
    }
    Ok(())
}

fn remote_source(field: &str, source: &Map<String, Value>, report: &mut FileReport) {
    let kind = source.get("source").and_then(Value::as_str);
    let required: &[&str] = match kind {
        Some("github") => &["repo"],
        Some("git" | "url" | "archive") => &["url"],
        Some("git-subdir") => &["url", "path"],
        Some("npm") => &["package"],
        Some("command") => &["command"],
        _ => {
            report.error(format!("{field}.source"), "Invalid plugin source type");
            return;
        }
    };
    for key in required {
        if !source
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
        {
            report.error(
                format!("{field}.source.{key}"),
                "Expected a nonempty string",
            );
        }
    }
    if kind == Some("command") {
        if let Some(command) = source.get("command").and_then(Value::as_str)
            && !command.is_empty()
            && let Err(error) = crate::plugins::command::validate_command_text(command)
        {
            report.error(format!("{field}.source.command"), error);
        }
        if let Some(timeout) = source.get("timeout")
            && !timeout.is_null()
            && !timeout
                .as_u64()
                .filter(|_| timeout.is_u64())
                .is_some_and(|seconds| (1..=600).contains(&seconds))
        {
            report.error(
                format!("{field}.source.timeout"),
                "Timeout must be a whole number from 1 to 600",
            );
        }
        if let Some(mode) = source.get("mode")
            && !mode.is_null()
            && !matches!(mode.as_str(), Some("copy" | "link"))
        {
            report.error(
                format!("{field}.source.mode"),
                "Mode must be \"copy\" or \"link\"",
            );
        }
    }
}
