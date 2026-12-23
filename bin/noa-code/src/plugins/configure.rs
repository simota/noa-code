use std::collections::BTreeMap;
use std::io;

use noa_code_tools::LocalPlugin;
use serde_json::{Map, Number, Value, json};

use crate::{settings::Settings, tui::safe_text};

use super::{InstalledPlugin, Store};

pub(super) fn run<'a>(
    store: Store<'a>,
    entry: &InstalledPlugin,
    settings: &'a Settings,
    json: bool,
    values_stdin: bool,
) -> Result<(), String> {
    let plugin = store.configuration_plugin(entry, settings)?;
    let fields = plugin.user_config_fields();
    let mut values = store.plugin_option_values(&entry.id, settings)?;
    let mut report = json!({"pluginId":entry.id,"displayName":plugin.display_name()});
    if values_stdin {
        let provided: BTreeMap<String, String> = serde_json::from_reader(io::stdin().lock())
            .map_err(|_| "Expected a JSON object of single-line strings on stdin")?;
        let changes = parse_options(&plugin, provided).and_then(|changes| {
            store
                .save_plugin_options(entry, changes.clone(), settings)
                .map_err(|error| (None, error))?;
            Ok(changes)
        });
        let changes = match changes {
            Ok(changes) => changes,
            Err((option, error)) => {
                if json {
                    report["refused"] = json!({"message":error});
                    if let Some(option) = option {
                        report["refused"]["option"] = json!(option);
                    }
                    println!("{report:#}");
                }
                return Err(error);
            }
        };
        report["saved"] = json!(changes.keys().collect::<Vec<_>>());
        values.extend(changes);
        report["unconfigured"] = json!(
            fields
                .keys()
                .filter(|key| { configured_option(&plugin, &values, key).is_none() })
                .collect::<Vec<_>>()
        );
        if json {
            println!("{report:#}");
        } else if report["saved"].as_array().is_some_and(Vec::is_empty) {
            println!("No options supplied.");
        } else {
            println!("Updated options for {}.", safe_text(&entry.id));
        }
        return Ok(());
    }

    let mut schema = fields.clone();
    let mut inputs = Map::new();
    let mut choices = Map::new();
    let mut configured = Vec::new();
    let mut unconfigured = Vec::new();
    if !json {
        println!(
            "Options for {} ({})",
            safe_text(plugin.display_name()),
            safe_text(&entry.id)
        );
    }
    for (key, field) in &mut schema {
        let sensitive = field["sensitive"] == true;
        if sensitive && let Some(field) = field.as_object_mut() {
            field.remove("default");
        }
        let value = configured_option(&plugin, &values, key);
        if value.is_some() {
            configured.push(key.clone());
        } else {
            unconfigured.push(key.clone());
        }
        let input = match value {
            Some(Value::Array(values)) => values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            Some(Value::String(text)) => text.clone(),
            Some(value) => value.to_string(),
            None if field["type"] == "boolean" && !sensitive => "false".into(),
            None => String::new(),
        };
        inputs.insert(key.clone(), json!(input));
        if let Some(options) = field.get("options") {
            choices.insert(key.clone(), options.clone());
        } else if field["type"] == "boolean" {
            choices.insert(key.clone(), json!(["true", "false"]));
        }
        if !json {
            let required = if field["required"] == true {
                "required"
            } else {
                "optional"
            };
            let state = if value.is_some() { "set" } else { "not set" };
            let sensitive = if sensitive { ", sensitive" } else { "" };
            let title = field["title"].as_str().expect("validated option title");
            println!(
                "  {key} — {} ({required}{sensitive}, {state})",
                safe_text(title)
            );
        }
    }
    if json {
        report["schema"] = json!(schema);
        report["choices"] = json!(choices);
        report["inputs"] = json!(inputs);
        report["configured"] = json!(configured);
        report["unconfigured"] = json!(unconfigured);
        println!("{report:#}");
    }
    Ok(())
}

fn configured_option<'a>(
    plugin: &LocalPlugin,
    values: &'a Map<String, Value>,
    key: &str,
) -> Option<&'a Value> {
    let value = values.get(key)?;
    plugin.validate_public_option(key, value).ok()?;
    match value {
        Value::String(text) if text.is_empty() => None,
        Value::Array(values) if values.is_empty() => None,
        _ => Some(value),
    }
}

fn parse_options(
    plugin: &LocalPlugin,
    provided: BTreeMap<String, String>,
) -> Result<Map<String, Value>, (Option<String>, String)> {
    let mut changes = Map::new();
    for (key, raw) in provided {
        let option_error = |reason: &str| {
            (
                Some(key.clone()),
                format!("Invalid value for plugin option {key:?} ({reason})"),
            )
        };
        let field = plugin
            .user_config_fields()
            .get(&key)
            .ok_or_else(|| (None, format!("This plugin has no option {key:?}")))?;
        if raw.contains(['\r', '\n', '\0']) {
            return Err(option_error("expected a single-line string"));
        }
        let text = raw.trim();
        let kind = field["type"].as_str().expect("validated option type");
        let value = match kind {
            "number" | "boolean" if text.is_empty() && field["required"] != true => continue,
            "number" => Value::Number(
                text.parse::<Number>()
                    .map_err(|_| option_error("expected a number"))?,
            ),
            "boolean" => Value::Bool(
                text.to_ascii_lowercase()
                    .parse::<bool>()
                    .map_err(|_| option_error("expected true or false"))?,
            ),
            _ if field["multiple"] == true => json!(
                text.split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<_>>()
            ),
            _ => Value::String(text.into()),
        };
        plugin
            .validate_public_option(&key, &value)
            .map_err(option_error)?;
        changes.insert(key, value);
    }
    Ok(changes)
}
