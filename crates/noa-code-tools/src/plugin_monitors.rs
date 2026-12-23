use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Map, Value};

pub const DEFAULT_FILE: &str = "monitors/monitors.json";
const SKILL_TRIGGER: &str = "on-skill-invoke:";

pub fn declarations(fields: &Map<String, Value>) -> impl Iterator<Item = (&'static str, &Value)> {
    [
        ("monitors", fields.get("monitors")),
        (
            "experimental.monitors",
            fields
                .get("experimental")
                .and_then(|experimental| experimental.get("monitors")),
        ),
    ]
    .into_iter()
    .filter_map(|(path, value)| value.map(|value| (path, value)))
}

#[derive(Clone, Deserialize)]
pub struct Definition {
    pub name: String,
    pub command: String,
    pub description: String,
    #[serde(default = "always")]
    pub when: String,
}

fn always() -> String {
    "always".into()
}

pub struct Issue {
    pub suffix: String,
    pub message: String,
}

impl Issue {
    fn new(suffix: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            suffix: suffix.into(),
            message: message.into(),
        }
    }
}

pub fn validate_declaration(value: &Value) -> Result<(), Vec<Issue>> {
    let Some(path) = value.as_str() else {
        return parse(value).map(|_| ());
    };
    let mut issues = Vec::new();
    if !path.starts_with("./") {
        issues.push(Issue::new("", "Invalid string: must start with \"./\""));
    }
    if !path.ends_with(".json") {
        issues.push(Issue::new("", "Invalid string: must end with \".json\""));
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(issues)
    }
}

pub fn parse(value: &Value) -> Result<Vec<Definition>, Vec<Issue>> {
    let Some(entries) = value
        .as_array()
        .filter(|entries| entries.iter().all(Value::is_object))
    else {
        return Err(vec![Issue::new("", "Invalid input")]);
    };
    let Ok(monitors) = Vec::<Definition>::deserialize(value) else {
        return Err(vec![Issue::new("", "Invalid input")]);
    };
    let mut issues = Vec::new();
    let mut names = BTreeSet::new();
    let mut duplicate_names = false;
    for (index, (monitor, entry)) in monitors.iter().zip(entries).enumerate() {
        for (key, text) in [
            ("name", &monitor.name),
            ("command", &monitor.command),
            ("description", &monitor.description),
        ] {
            if text.is_empty() {
                issues.push(Issue::new(
                    format!(".{index}.{key}"),
                    "Too small: expected string to have >=1 characters",
                ));
            }
        }
        if monitor.when != "always" {
            if !monitor.when.starts_with(SKILL_TRIGGER) {
                issues.push(Issue::new(
                    format!(".{index}.when"),
                    "Invalid string: must start with \"on-skill-invoke:\"",
                ));
            }
            if monitor.when.encode_utf16().count() <= SKILL_TRIGGER.len() {
                issues.push(Issue::new(
                    format!(".{index}.when"),
                    "on-skill-invoke: must specify a skill name",
                ));
            }
        }
        let unrecognized: Vec<_> = entry
            .as_object()
            .expect("deserialized monitor object")
            .keys()
            .filter(|key| !matches!(key.as_str(), "name" | "command" | "description" | "when"))
            .map(|key| format!("{key:?}"))
            .collect();
        match unrecognized.as_slice() {
            [] => {}
            [key] => issues.push(Issue::new(
                format!(".{index}"),
                format!("Unrecognized key: {key}"),
            )),
            keys => issues.push(Issue::new(
                format!(".{index}"),
                format!("Unrecognized keys: {}", keys.join(", ")),
            )),
        }
        duplicate_names |= !names.insert(monitor.name.as_str());
    }
    if duplicate_names {
        issues.push(Issue::new(
            "",
            "Monitor names must be unique within a plugin",
        ));
    }
    if issues.is_empty() {
        Ok(monitors)
    } else {
        Err(issues)
    }
}
