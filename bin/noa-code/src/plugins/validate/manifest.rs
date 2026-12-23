use std::io;
use std::path::Path;

use serde_json::Value;

use super::{FileReport, Kind, Reader};

mod configs;
mod fields;
mod marketplace;
mod paths;
mod plugin;

pub(super) use configs::{config_files, external_configs};
use fields::expected;
pub(in crate::plugins) use fields::reserved_plugin_name;
use marketplace::marketplace;
pub(super) use paths::{path_values, relative, theme_paths};
use plugin::plugin;

const STRINGS: &[&str] = &[
    "displayName",
    "version",
    "description",
    "homepage",
    "repository",
    "license",
    "icon",
    "documentationUrl",
    "supportUrl",
    "privacyPolicyUrl",
    "termsOfServiceUrl",
    "types",
];
const OBJECTS: &[&str] = &[
    "author",
    "metadata",
    "engines",
    "userConfig",
    "network",
    "experimental",
];
const ARRAYS: &[&str] = &["keywords", "dependencies", "channels"];
const PATHS: &[&str] = &[
    "commands",
    "hooks",
    "agents",
    "skills",
    "outputStyles",
    "lspServers",
    "mcpServers",
    "workflows",
    "themes",
    "monitors",
];
const DIRECTORY_FIELDS: &[&str] = &[
    "icon",
    "documentationUrl",
    "supportUrl",
    "privacyPolicyUrl",
    "termsOfServiceUrl",
];

pub(super) fn kind(path: &Path) -> Option<Kind> {
    if path.ends_with("marketplace.json") {
        Some(Kind::Marketplace)
    } else if path.ends_with("plugin.json")
        || path
            .parent()
            .is_some_and(|path| path.ends_with(".claude-plugin"))
    {
        Some(Kind::Plugin)
    } else {
        None
    }
}

pub(super) fn read(
    reader: Reader<'_>,
    root: &Path,
    file: &Path,
    specified: Option<Kind>,
) -> io::Result<(FileReport, Option<Value>)> {
    let text = reader.text(file)?;
    read_text(reader, root, file, specified, &text)
}

pub(super) fn read_text(
    reader: Reader<'_>,
    root: &Path,
    file: &Path,
    specified: Option<Kind>,
    text: &str,
) -> io::Result<(FileReport, Option<Value>)> {
    let value = match serde_json::from_str::<Value>(text) {
        Ok(value) => value,
        Err(error) => {
            let mut result = FileReport::new(file, specified.unwrap_or(Kind::Plugin));
            result.error("json", format!("Invalid JSON syntax: {error}"));
            return Ok((result, None));
        }
    };
    let kind = specified.unwrap_or_else(|| {
        if value["plugins"].is_array()
            || value.get("owner").is_some()
                && (value.get("plugins").is_some() || value.get("author").is_none())
        {
            Kind::Marketplace
        } else {
            Kind::Plugin
        }
    });
    let mut result = FileReport::new(file, kind);
    if let Some(fields) = value.as_object() {
        if kind == Kind::Marketplace {
            marketplace(reader, root, fields, &mut result)?;
        } else {
            plugin(root, fields, &mut result)?;
        }
    } else {
        expected(&mut result, "", Some(&value), "object");
    }
    Ok((result, Some(value)))
}
