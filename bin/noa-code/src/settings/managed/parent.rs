use serde_json::{Map, Value};

pub(crate) struct ParentSettings(pub(super) Map<String, Value>);

impl ParentSettings {
    pub(crate) fn from_argument(raw: &str) -> Option<Self> {
        let values = serde_json::from_str::<Map<String, Value>>(raw).ok()?;
        Some(Self::from_object(&values))
    }

    pub(crate) fn from_object(values: &Map<String, Value>) -> Self {
        let mut filtered = Map::new();
        for key in [
            "allowManagedPermissionRulesOnly",
            "disableSkillShellExecution",
            "disableCommandPluginSources",
        ] {
            if values.get(key).and_then(Value::as_bool) == Some(true) {
                filtered.insert(key.into(), Value::Bool(true));
            }
        }
        if values.get("disableAllHooks").and_then(Value::as_bool) == Some(true)
            || values.get("allowManagedHooksOnly").and_then(Value::as_bool) == Some(true)
        {
            filtered.insert("allowManagedHooksOnly".into(), Value::Bool(true));
        }
        for key in ["allowedHttpHookUrls", "httpHookAllowedEnvVars"] {
            if values
                .get(key)
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
            {
                filtered.insert(key.into(), Value::Array(Vec::new()));
            }
        }
        if let Some(value) = values.get("sandbox").and_then(Value::as_object) {
            let mut sandbox = Map::new();
            if value.get("enabled").and_then(Value::as_bool) == Some(true) {
                sandbox.insert("enabled".into(), Value::Bool(true));
            }
            for (section, keys) in [
                ("filesystem", &["denyRead", "denyWrite"][..]),
                ("network", &["allowedDomains", "deniedDomains"][..]),
            ] {
                let Some(input) = value.get(section).and_then(Value::as_object) else {
                    continue;
                };
                let mut settings: Map<String, Value> = keys
                    .iter()
                    .filter_map(|&key| {
                        let values = input.get(key)?.as_array()?;
                        Some((key.into(), Value::Array(string_entries(values).collect())))
                    })
                    .collect();
                if section == "network"
                    && input
                        .get("allowManagedDomainsOnly")
                        .and_then(Value::as_bool)
                        == Some(true)
                {
                    settings.insert("allowManagedDomainsOnly".into(), Value::Bool(true));
                }
                if !settings.is_empty() {
                    sandbox.insert(section.into(), Value::Object(settings));
                }
            }
            if !sandbox.is_empty() {
                filtered.insert("sandbox".into(), Value::Object(sandbox));
            }
        }
        if values.get("disableAutoMode").and_then(Value::as_str) == Some("disable") {
            filtered.insert("disableAutoMode".into(), Value::from("disable"));
        }
        for key in ["availableModels", "deniedModels"] {
            if let Some(entries) = values.get(key).and_then(Value::as_array) {
                filtered.insert(key.into(), Value::Array(string_entries(entries).collect()));
            }
        }
        if let Some(values) = values.get("permissions").and_then(Value::as_object) {
            let mut permissions = Map::new();
            for key in ["allow", "ask", "deny", "additionalDirectories"] {
                if let Some(entries) = values.get(key).and_then(Value::as_array) {
                    permissions.insert(
                        key.into(),
                        Value::Array(
                            string_entries(entries)
                                .filter(|rule| {
                                    key == "additionalDirectories" || !negative_file_pattern(rule)
                                })
                                .collect(),
                        ),
                    );
                }
            }
            for key in [
                "blockReadsOutsideWorkingDirectories",
                "blockWritesOutsideWorkingDirectories",
                "denyInsteadOfPrompting",
            ] {
                if values.get(key).and_then(Value::as_bool) == Some(true) {
                    permissions.insert(key.into(), Value::Bool(true));
                }
            }
            for key in ["disableAutoMode", "disableBypassPermissionsMode"] {
                if values.get(key).and_then(Value::as_str) == Some("disable") {
                    permissions.insert(key.into(), Value::from("disable"));
                }
            }
            if !permissions.is_empty() {
                filtered.insert("permissions".into(), Value::Object(permissions));
            }
        }
        Self(filtered)
    }

    pub(crate) fn argument(&self) -> String {
        format!("--managed-settings={}", Value::Object(self.0.clone()))
    }
}

fn string_entries(entries: &[Value]) -> impl Iterator<Item = Value> + '_ {
    entries.iter().filter(|value| value.is_string()).cloned()
}

fn negative_file_pattern(rule: &Value) -> bool {
    rule.as_str()
        .and_then(|rule| rule.split_once('('))
        .is_some_and(|(tool, pattern)| {
            matches!(tool.trim().to_ascii_lowercase().as_str(), "read" | "edit")
                && pattern.trim_start().starts_with('!')
        })
}
