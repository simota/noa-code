use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use super::mcp::json_components;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::context::{checked_context_file, read_context, valid_name};
use crate::{PermissionRules, plugin_monitors};

use super::components::{component_path, monitor_issues, paths};
use super::{CommandSource, MANIFEST, ManifestCommand, PluginCommand, PluginManifest};

impl<'a> PluginManifest<'a> {
    pub(super) fn load(
        root: &Path,
        fallback: Option<&str>,
        rules: &PermissionRules,
    ) -> io::Result<Self> {
        Self::load_with_entry(root, fallback, rules, None)
    }

    pub(super) fn load_with_entry(
        root: &Path,
        fallback: Option<&str>,
        rules: &PermissionRules,
        entry: Option<&'a Value>,
    ) -> io::Result<Self> {
        let raw = optional_configuration(root, &root.join(MANIFEST), rules)?;
        let on_disk = raw.is_some();
        let mut manifest: Option<Map<String, Value>> =
            raw.as_deref().map(serde_json::from_str).transpose()?;
        let mut marketplace_error = None;
        if let Some(entry) = entry {
            let strict = entry
                .get("strict")
                .map_or(Some(true), Value::as_bool)
                .ok_or_else(|| {
                    io::Error::new(ErrorKind::InvalidData, "strict must be a boolean")
                })?;
            if on_disk
                && !strict
                && [
                    "commands",
                    "agents",
                    "skills",
                    "hooks",
                    "outputStyles",
                    "themes",
                ]
                .iter()
                .any(|field| entry.get(field).is_some())
            {
                marketplace_error = Some(format!(
                    "Plugin {} has conflicting manifests: both plugin.json and marketplace entry specify components",
                    fallback.unwrap_or_default()
                ));
            } else if entry.get("hooks").is_some_and(|hooks| !hooks.is_object()) {
                marketplace_error = Some(
                    "Hook paths and arrays are not yet supported in a marketplace entry".into(),
                );
            }
            if !on_disk {
                manifest = entry.as_object().cloned();
            }
        }
        let fallback = fallback.or_else(|| root.file_name().and_then(|name| name.to_str()));
        let name = match &manifest {
            Some(manifest) => manifest.get("name").and_then(Value::as_str),
            None => fallback,
        }
        .filter(|name| valid_name(name))
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "invalid plugin name"))?
        .to_owned();
        let mut fields = manifest.unwrap_or_default();
        let raw = match (raw, entry) {
            (None, Some(entry)) => Some(serde_json::to_string(entry)?),
            (raw, _) => raw,
        };
        if let Some(entry) = entry {
            for field in ["displayName", "description"] {
                if let Some(value) = entry.get(field) {
                    fields.insert(field.into(), value.clone());
                }
            }
            if !on_disk {
                fields.remove("dependencies");
            }
        }
        for (field, declaration) in plugin_monitors::declarations(&fields) {
            if let Err(issues) = plugin_monitors::validate_declaration(declaration) {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    monitor_issues(field, issues),
                ));
            }
        }
        let default_enabled = entry
            .and_then(|entry| entry.get("defaultEnabled"))
            .or_else(|| fields.get("defaultEnabled"))
            .map_or(Some(true), Value::as_bool)
            .ok_or_else(|| {
                io::Error::new(ErrorKind::InvalidData, "defaultEnabled must be a boolean")
            })?;
        let version = fields
            .get("version")
            .and_then(Value::as_str)
            .or_else(|| entry.and_then(|entry| entry["version"].as_str()))
            .map(str::to_owned);
        let scoped_skills = entry.is_some_and(|entry| {
            matches!(entry["source"].as_str(), Some("." | "./")) && entry.get("skills").is_some()
        });
        Ok(Self {
            name,
            version,
            default_enabled,
            fields,
            raw,
            supplemental: entry.filter(|_| on_disk),
            scoped_skills,
            marketplace_error,
        })
    }

    pub(super) fn component_paths(
        &self,
        root: &Path,
        kind: &str,
        default: &str,
    ) -> io::Result<Vec<PathBuf>> {
        let base = self.fields.get(kind);
        let extra = self.supplemental.and_then(|entry| entry.get(kind));
        let mut locations = match base {
            Some(config) => paths(root, kind, Some(config))?,
            None => vec![root.join(default)],
        };
        locations.extend(paths(root, kind, extra)?);
        Ok(locations)
    }

    pub(super) fn hooks(
        &self,
        root: &Path,
        rules: &PermissionRules,
    ) -> io::Result<Map<String, Value>> {
        let mut hooks = plugin_hooks(root, self.fields.get("hooks"), rules)?;
        if let Some(extra) = self
            .supplemental
            .and_then(|entry| entry["hooks"].as_object())
        {
            for (event, groups) in extra {
                validate_hook_groups(event, groups)?;
                hooks.insert(event.clone(), groups.clone());
            }
        }
        Ok(hooks)
    }
}

pub(super) fn parse_command_map(
    root: &Path,
    entries: &Map<String, Value>,
) -> io::Result<BTreeMap<String, PluginCommand>> {
    entries
        .iter()
        .map(|(name, config)| {
            if !valid_name(name) {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("invalid plugin command name {name:?}"),
                ));
            }
            let command: ManifestCommand = ManifestCommand::deserialize(config)?;
            let source = match (command.source, command.content) {
                (Some(path), None) => {
                    let path = component_path(root, "command source", &path)?;
                    if path.extension().is_none_or(|ext| ext != "md") || !path.is_file() {
                        return Err(io::Error::new(
                            ErrorKind::InvalidData,
                            format!("source for plugin command {name:?} must be a Markdown file"),
                        ));
                    }
                    CommandSource::File(path)
                }
                (None, Some(body)) => CommandSource::Inline(body.into()),
                _ => {
                    return Err(io::Error::new(
                        ErrorKind::InvalidData,
                        format!(
                            "plugin command {name:?} requires exactly one of source or content"
                        ),
                    ));
                }
            };
            Ok((
                name.clone(),
                PluginCommand {
                    source,
                    description: command.description,
                    argument_hint: command.argument_hint,
                    model: command.model,
                },
            ))
        })
        .collect()
}

pub(super) fn optional_object(
    root: &Path,
    path: &Path,
    rules: &PermissionRules,
) -> io::Result<Option<Map<String, Value>>> {
    Ok(optional_configuration(root, path, rules)?
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?)
}

pub(super) fn optional_configuration(
    root: &Path,
    path: &Path,
    rules: &PermissionRules,
) -> io::Result<Option<String>> {
    match path.symlink_metadata() {
        Ok(_) => read_configuration(root, path, rules).map(Some),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn read_object(
    root: &Path,
    path: &Path,
    rules: &PermissionRules,
) -> io::Result<Map<String, Value>> {
    Ok(serde_json::from_str(&read_configuration(
        root, path, rules,
    )?)?)
}

pub(super) fn read_configuration(
    root: &Path,
    path: &Path,
    rules: &PermissionRules,
) -> io::Result<String> {
    let path = checked_context_file(root, path, rules).ok_or_else(|| {
        io::Error::new(
            ErrorKind::PermissionDenied,
            format!("cannot read plugin configuration {}", path.display()),
        )
    })?;
    read_context(&path)
}

fn plugin_hooks(
    root: &Path,
    config: Option<&Value>,
    rules: &PermissionRules,
) -> io::Result<Map<String, Value>> {
    let mut hooks = Map::new();
    for events in json_components(root, "hooks/hooks.json", "hooks", config, rules)? {
        for (event, groups) in events {
            let groups = validate_hook_groups(&event, &groups)?;
            hooks
                .entry(event)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .expect("hook groups")
                .extend(groups.iter().cloned());
        }
    }
    Ok(hooks)
}

fn validate_hook_groups<'a>(event: &str, groups: &'a Value) -> io::Result<&'a [Value]> {
    groups.as_array().map(Vec::as_slice).ok_or_else(|| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("plugin hook {event} must contain a list of matchers"),
        )
    })
}
