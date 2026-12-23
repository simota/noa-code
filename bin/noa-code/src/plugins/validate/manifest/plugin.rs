use std::io;
use std::path::Path;

use noa_code_tools::plugin_monitors;
use serde_json::{Map, Value};

use super::super::FileReport;
use super::fields::{
    author, brand, expected, known_plugin_field, name, name_words, reserved_plugin_name, unknown,
};
use super::paths::{check_paths, path_list_on_disk, path_list_schema, theme_paths};
use super::{ARRAYS, OBJECTS, PATHS, STRINGS};
use crate::plugins::Dependency;

pub(super) fn plugin(
    root: &Path,
    fields: &Map<String, Value>,
    report: &mut FileReport,
) -> io::Result<()> {
    name("name", fields.get("name"), report);
    for (keys, kind) in [
        (STRINGS, "string"),
        (OBJECTS, "object"),
        (ARRAYS, "array"),
        (&["defaultEnabled"][..], "boolean"),
    ] {
        for &key in keys {
            if let Some(value) = fields.get(key) {
                expected(report, key, Some(value), kind);
            }
        }
    }
    if let Some(value) = fields.get("author").filter(|value| value.is_object()) {
        author(report, "author", value);
    }
    if let Some(keywords) = fields.get("keywords").and_then(Value::as_array) {
        for (index, value) in keywords.iter().enumerate() {
            expected(report, &format!("keywords.{index}"), Some(value), "string");
        }
    }
    if fields.contains_key("dependencies")
        && let Err(error) = Dependency::read_list(fields.get("dependencies"), "validation")
        && fields["dependencies"].is_array()
    {
        report.error("dependencies", error);
    }
    if let Some(options) = fields.get("userConfig").and_then(Value::as_object) {
        user_config(options, report);
    }
    let experimental = fields.get("experimental");
    for (key, value) in [
        ("outputStyles", fields.get("outputStyles")),
        ("workflows", fields.get("workflows")),
        ("themes", fields.get("themes")),
        (
            "experimental.themes",
            experimental.and_then(|value| value.get("themes")),
        ),
    ] {
        if let Some(value) = value {
            path_list_schema(key, value, report);
        }
    }
    for (field, value) in plugin_monitors::declarations(fields) {
        if let Err(issues) = plugin_monitors::validate_declaration(value) {
            for issue in issues {
                report.error(format!("{field}{}", issue.suffix), issue.message);
            }
        }
    }
    let schema_valid = report.errors.is_empty();
    for key in fields.keys() {
        if matches!(key.as_str(), "themes" | "monitors") {
            report.warn(
                key,
                format!("'{key}' is an experimental component; declare it under 'experimental.{key}' instead of at the top level. Top-level still loads for now but will be removed in a future release."),
            );
        } else if key == "bin" {
            report.warn(
                key,
                "Unknown field 'bin' (commonly seen in an npm package.json). Claude Code ignores unrecognized fields at load time, so it's safe to keep.",
            );
        } else if !known_plugin_field(key) {
            unknown(report, key.clone(), key);
        }
    }
    for &key in PATHS {
        match key {
            "themes" => {
                if let Some((field, value)) = theme_paths(fields) {
                    path_list_on_disk(root, field, value, report)?;
                }
            }
            "monitors" => {
                if let Some((field, value)) = plugin_monitors::declarations(fields).last()
                    && value.is_string()
                {
                    path_list_on_disk(root, field, value, report)?;
                }
            }
            "outputStyles" | "workflows" => {
                if let Some(value) = fields.get(key) {
                    path_list_on_disk(root, key, value, report)?;
                }
            }
            _ => check_paths(root, key, fields.get(key), report)?,
        }
    }
    if schema_valid {
        let plugin_name = fields["name"].as_str().expect("name was validated");
        if reserved_plugin_name(plugin_name) {
            report.error(
                "name",
                format!(
                    "Plugin name {plugin_name:?} is reserved: it passes as one of Anthropic's own"
                ),
            );
        } else if name_words(plugin_name).iter().any(|word| brand(word)) {
            report.warn(
                "name",
                format!("Plugin name {plugin_name:?} reads as one of Anthropic's own"),
            );
        }
        if !plugin_name
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b'-')
        {
            report.warn(
                "name",
                format!("Plugin name {plugin_name:?} is not kebab-case"),
            );
        }
        for (key, message) in [
            ("version", "No version specified"),
            ("description", "No description provided"),
            ("author", "No author information provided"),
        ] {
            if fields
                .get(key)
                .is_none_or(|value| value.as_str() == Some(""))
            {
                report.warn(key, message);
            }
        }
    }
    Ok(())
}

pub(super) fn user_config(options: &Map<String, Value>, report: &mut FileReport) {
    for (key, value) in options {
        let id = format!("userConfig.{key}");
        let Some(option) = value.as_object() else {
            expected(report, &id, Some(value), "object");
            continue;
        };
        for field in ["type", "title", "description"] {
            expected(
                report,
                &format!("{id}.{field}"),
                option.get(field),
                "string",
            );
        }
        if let Some(kind) = value["type"].as_str()
            && !matches!(kind, "string" | "number" | "boolean" | "directory" | "file")
        {
            report.error(format!("{id}.type"), "Invalid option type");
        }
        for field in ["required", "sensitive", "multiple"] {
            if let Some(value) = option.get(field) {
                expected(report, &format!("{id}.{field}"), Some(value), "boolean");
            }
        }
        for key in option.keys() {
            if !matches!(
                key.as_str(),
                "type"
                    | "title"
                    | "description"
                    | "required"
                    | "default"
                    | "sensitive"
                    | "multiple"
                    | "options"
                    | "placeholder"
                    | "min"
                    | "max"
            ) {
                report.error(format!("{id}.{key}"), format!("Unrecognized key: {key:?}"));
            }
        }
    }
}
