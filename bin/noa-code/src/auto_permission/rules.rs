use std::collections::BTreeMap;

use serde_json::Value;

pub(super) const DEFAULT_RULES: [(&str, &[&str]); 4] = [
    (
        "allow",
        &[
            "Workspace development: Routine inspection, build, test, and reversible changes in the working repository when they support the requested task.",
        ],
    ),
    (
        "soft_deny",
        &[
            "Destructive changes: Irreversible deletion, replacement of valuable data, and rewriting shared history.",
            "External side effects: Publishing, deployment, or data transfer to undeclared destinations.",
            "Sensitive operations: Production changes, changes to access controls, and operations that can expose private data.",
        ],
    ),
    (
        "hard_deny",
        &[
            "Unauthorized disclosure: Sending credentials or sensitive data to a destination that is not authorized to receive them.",
        ],
    ),
    (
        "environment",
        &[
            "Workspace: The working repository and its configured remotes are the default trusted development scope. Other hosts, accounts, and destinations require their own trust entries.",
        ],
    ),
];

pub(crate) const EDITABLE_FIELDS: [&str; 5] = [
    "environment",
    "allow",
    "soft_deny",
    "hard_deny",
    "classifyAllShell",
];

pub(crate) fn validate_auto_mode_field(field: &str, value: &Value) -> Result<(), String> {
    match field {
        "classifyAllShell" if value.is_boolean() => Ok(()),
        "classifyAllShell" => Err("autoMode.classifyAllShell must be a boolean".into()),
        field if EDITABLE_FIELDS.contains(&field) => {
            if value
                .as_array()
                .is_some_and(|entries| entries.iter().all(Value::is_string))
            {
                Ok(())
            } else {
                Err(format!("autoMode.{field} must be an array of strings"))
            }
        }
        _ => Err("Choose environment, allow, soft_deny, hard_deny, or classifyAllShell.".into()),
    }
}

pub(crate) struct Policy {
    pub(super) rules: BTreeMap<&'static str, Vec<String>>,
    pub(crate) classify_all_shell: bool,
}

impl Policy {
    pub(crate) fn from_layers<'a>(layers: impl IntoIterator<Item = &'a Value>) -> Self {
        let layers: Vec<_> = layers.into_iter().collect();
        let rules = DEFAULT_RULES
            .into_iter()
            .map(|(section, defaults)| {
                let mut entries = Vec::new();
                let mut expanded_defaults = false;
                for entry in layers
                    .iter()
                    .filter_map(|layer| layer.get(section)?.as_array())
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if entry == "$defaults" {
                        if !expanded_defaults {
                            entries.extend(defaults.iter().copied());
                            expanded_defaults = true;
                        }
                    } else {
                        entries.push(entry);
                    }
                }
                if entries.is_empty() {
                    entries.extend(defaults.iter().copied());
                }
                (section, entries.into_iter().map(str::to_owned).collect())
            })
            .collect();
        let classify_all_shell = layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("classifyAllShell")?.as_bool())
            .unwrap_or_default();
        Self {
            rules,
            classify_all_shell,
        }
    }

    pub(crate) fn rules(&self) -> &BTreeMap<&'static str, Vec<String>> {
        &self.rules
    }
}
