use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

use noa_code_agent::InstructionSources;
use noa_code_tools::{FilePermissions, PermissionRules};
use serde_json::{Map, Value, json};

use super::{EFFORTS, LocalSettings, file_layers, managed, object, read_file};

pub(crate) struct AppliedModel {
    pub model: String,
    pub effort: String,
    pub fast_mode: crate::model_controls::FastModeStatus,
    pub ultracode_requested: Option<bool>,
    pub ultracode_available: bool,
}

pub(crate) struct Sources<'a> {
    pub cwd: &'a Path,
    pub config: Option<&'a Path>,
    pub selected: InstructionSources,
    pub flag_settings: Option<&'a Map<String, Value>>,
    pub managed: &'a managed::PluginPolicy,
    pub rules: &'a PermissionRules,
}

pub(crate) enum Update {
    LocalStyle(String),
    UserEffort(String),
}

pub(crate) struct UpdateError {
    pub message: String,
    pub code: Option<&'static str>,
}

pub(crate) struct FlagPatch<'a>(&'a Map<String, Value>);

impl<'a> FlagPatch<'a> {
    pub(crate) fn parse(request: &'a Value) -> Result<Self, String> {
        let settings = request_settings(request, "apply_flag_settings")?;
        let invalid: Vec<_> = ["model", "agent", "fastMode"]
            .into_iter()
            .filter(|key| {
                settings.get(*key).is_some_and(|value| {
                    !value.is_null()
                        && if *key == "fastMode" {
                            !value.is_boolean()
                        } else {
                            !value.is_string()
                        }
                })
            })
            .collect();
        if !invalid.is_empty() {
            return Err(format!(
                "apply_flag_settings: nothing in this request was applied and earlier settings stay in force. Fix or remove these invalid settings and send it again: {}",
                invalid.join(", ")
            ));
        }
        if let Some(auto) = settings.get("autoMode").filter(|auto| !auto.is_null()) {
            let auto = auto
                .as_object()
                .ok_or("apply_flag_settings: autoMode must be an object or null")?;
            for key in crate::auto_permission::EDITABLE_FIELDS {
                if let Some(value) = auto.get(key) {
                    crate::auto_permission::validate_auto_mode_field(key, value)
                        .map_err(|error| format!("apply_flag_settings: {error}"))?;
                }
            }
        }
        if settings.contains_key("skillOverrides") {
            return Err("apply_flag_settings: unsupported live settings: skillOverrides".into());
        }
        Ok(Self(settings))
    }

    pub(crate) fn model(&self) -> Option<&'a str> {
        self.0
            .get("model")
            .map(|model| model.as_str().unwrap_or("default"))
    }

    pub(crate) fn effort(&self) -> Option<&'static str> {
        let value = self.0.get("effortLevel")?;
        if value.is_null() {
            Some("auto")
        } else if value == "ultracode" {
            Some("xhigh")
        } else {
            EFFORTS.into_iter().find(|level| value == *level)
        }
    }

    pub(crate) fn ultracode(&self) -> Option<bool> {
        self.0
            .get("ultracode")
            .and_then(|value| value.as_bool().or_else(|| value.is_null().then_some(false)))
            .or_else(|| {
                self.0
                    .get("effortLevel")
                    .is_some_and(|value| value == "ultracode")
                    .then_some(true)
            })
    }

    pub(crate) fn fast_mode(&self) -> Option<Option<bool>> {
        self.0.get("fastMode").map(Value::as_bool)
    }

    pub(crate) fn permissions(&self) -> Option<&Value> {
        self.0.get("permissions")
    }

    pub(crate) fn hooks(&self) -> Option<&Value> {
        self.0.get("hooks")
    }

    pub(crate) fn agent(&self) -> Option<Option<&str>> {
        self.0.get("agent").map(Value::as_str)
    }

    pub(crate) fn merge_into(&self, flags: &mut Map<String, Value>) {
        for (key, value) in self.0 {
            if key == "ultracode" && !value.is_null() && !value.is_boolean() {
                continue;
            }
            if value.is_null() && key != "autoMode"
                || key == "effortLevel" && (value == "ultracode" || self.effort().is_none())
            {
                flags.remove(key);
            } else {
                flags.insert(key.clone(), value.clone());
            }
        }
    }
}

pub(crate) fn compile_flag_permissions(
    cwd: &Path,
    value: &Value,
) -> Result<FilePermissions, String> {
    if value.is_null() {
        return Ok(FilePermissions::default());
    }
    let permissions = value
        .as_object()
        .ok_or("apply_flag_settings: permissions must be an object or null")?;
    for (key, entries) in permissions {
        if !matches!(key.as_str(), "allow" | "ask" | "deny") {
            return Err(format!(
                "apply_flag_settings: unsupported live setting permissions.{}",
                crate::tui::safe_text(key)
            ));
        }
        if !entries
            .as_array()
            .is_some_and(|entries| entries.iter().all(Value::is_string))
        {
            return Err(format!(
                "apply_flag_settings: permissions.{key} must be an array of strings"
            ));
        }
    }
    let settings = Map::from_iter([("permissions".to_owned(), value.clone())]);
    FilePermissions::compile(cwd, cwd, false, &settings, &Map::new())
        .map_err(|error| format!("apply_flag_settings: permissions: {error}"))
}

fn request_settings<'a>(
    request: &'a Value,
    subtype: &str,
) -> Result<&'a Map<String, Value>, String> {
    let kind = match request.get("settings") {
        Some(Value::Object(settings)) => return Ok(settings),
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Array(_)) => "array",
        Some(Value::String(_)) => "string",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
    };
    Err(format!(
        "{subtype} requires \x60settings\x60 to be an object, got {kind}"
    ))
}

impl From<String> for UpdateError {
    fn from(message: String) -> Self {
        Self {
            message,
            code: None,
        }
    }
}

impl Update {
    pub(crate) fn parse(
        request: &Value,
        selected: InstructionSources,
    ) -> Result<Self, UpdateError> {
        let settings = request_settings(request, "update_settings")?;
        let source = request["source"].as_str().unwrap_or("undefined");
        let (key, enabled) = match source {
            "localSettings" => ("outputStyle", selected.local),
            "userSettings" => ("effortLevel", selected.user),
            _ => {
                return Err(format!(
                    "update_settings: unsupported source {}",
                    crate::tui::safe_text(source)
                )
                .into());
            }
        };
        if !enabled {
            return Err(format!("update_settings: the {source} source is disabled for this session (--setting-sources)").into());
        }
        if settings.is_empty() {
            return Err("update_settings requires at least one key"
                .to_owned()
                .into());
        }
        let other: Vec<_> = settings
            .keys()
            .filter(|name| name.as_str() != key)
            .cloned()
            .collect();
        if !other.is_empty() {
            return Err(format!(
                "update_settings keys not allowed: {}",
                crate::tui::safe_text(&other.join(", "))
            )
            .into());
        }
        let value = settings[key].as_str().ok_or_else(|| {
            format!("update_settings values must be strings (deletion is not supported): {key}")
        })?;
        if source == "localSettings" {
            return Ok(Self::LocalStyle(value.to_owned()));
        }
        let level = value.trim().to_ascii_lowercase();
        if !EFFORTS.contains(&level.as_str()) {
            return Err(UpdateError {
                message:
                    "update_settings: effortLevel must be one of low, medium, high, xhigh, max"
                        .into(),
                code: Some("invalid_effort_level"),
            });
        }
        Ok(Self::UserEffort(level))
    }
}

impl Sources<'_> {
    pub(crate) fn report(
        &self,
        applied: Option<&AppliedModel>,
        overrides: &Map<String, Value>,
    ) -> Result<Value, String> {
        let local = self
            .selected
            .local
            .then(|| LocalSettings::for_workspace(self.cwd));
        let mut layers = Vec::new();
        for file in file_layers(self.cwd, self.config, self.selected, local.as_ref()) {
            if !self.rules.permits_context_file(&file.path) {
                continue;
            }
            match read_file(&file.path, file.root) {
                Ok(bytes) => {
                    if let Some(layer) = object(&bytes) {
                        append(&mut layers, file.source, public_settings(layer));
                    }
                }
                Err(error)
                    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
                Err(error) => return Err(format!("Cannot read {}: {error}", file.source)),
            }
        }
        let fast_mode = applied.and_then(|model| model.fast_mode.print_opt_in());
        if self.flag_settings.is_some() || !overrides.is_empty() || fast_mode.is_some() {
            let mut flags = self.flag_settings.cloned().unwrap_or_default();
            merge(&mut flags, overrides.clone());
            if let Some(enabled) = fast_mode {
                flags.insert("fastMode".into(), Value::from(enabled));
            }
            append(&mut layers, "flagSettings", public_settings(flags));
        }
        for policy in self.policy()?.iter() {
            append(
                &mut layers,
                "policySettings",
                public_settings(policy.clone()),
            );
        }
        let mut effective = Map::new();
        let sources: Vec<_> = layers
            .into_iter()
            .map(|(source, settings)| {
                merge(&mut effective, settings.clone());
                json!({"source":source,"settings":settings})
            })
            .collect();
        let mut applied_model =
            json!({"model":applied.map(|it| &it.model),"effort":applied.map(|it| &it.effort)});
        if let Some(requested) = applied.and_then(|it| it.ultracode_requested) {
            let available = applied.is_some_and(|it| it.ultracode_available);
            applied_model["ultracodeRequested"] = Value::Bool(requested);
            applied_model["ultracodeAvailable"] = Value::Bool(available);
            applied_model["ultracode"] = Value::Bool(available && requested);
        }
        Ok(
            json!({"effective":effective,"sources":sources,"served_settings_state":"ineligible",
            "applied":applied_model}),
        )
    }

    pub(crate) fn output_style_override(&self) -> Result<Option<String>, String> {
        let policy = self.policy()?;
        if let Some(style) = policy.iter().rev().find_map(output_style) {
            return Ok(Some(style));
        }
        Ok(self.flag_settings.and_then(output_style))
    }

    fn policy(&self) -> Result<Arc<[Map<String, Value>]>, String> {
        self.managed
            .reload()
            .map(|policy| policy.configuration().1)
            .map_err(|error| format!("Cannot read managed settings: {error}"))
    }
}

fn output_style(settings: &Map<String, Value>) -> Option<String> {
    settings.get("outputStyle")?.as_str().map(str::to_owned)
}

fn append(
    layers: &mut Vec<(&'static str, Map<String, Value>)>,
    source: &'static str,
    settings: Map<String, Value>,
) {
    if let Some((previous, values)) = layers.last_mut()
        && *previous == source
    {
        merge(values, settings);
    } else {
        layers.push((source, settings));
    }
}

fn merge(settings: &mut Map<String, Value>, next: Map<String, Value>) {
    for (key, value) in next {
        match (settings.get_mut(&key), value) {
            (Some(Value::Object(current)), Value::Object(next)) => merge(current, next),
            (Some(Value::Array(current)), Value::Array(next)) => {
                for entry in next {
                    if !current.contains(&entry) {
                        current.push(entry);
                    }
                }
            }
            (_, value) => {
                settings.insert(key, value);
            }
        }
    }
}

fn public_settings(layer: Map<String, Value>) -> Map<String, Value> {
    layer
        .into_iter()
        .filter_map(|(key, value)| {
            let value = match key.as_str() {
                "model" | "agent" | "fallbackModel" | "outputStyle" | "effortLevel"
                | "maxEffortLevel" | "theme" | "defaultShell" => {
                    Value::String(value.as_str()?.to_owned())
                }
                "availableModels" => Value::Array(
                    value
                        .as_array()?
                        .iter()
                        .filter(|value| value.is_string())
                        .cloned()
                        .collect(),
                ),
                "alwaysThinkingEnabled"
                | "showThinkingSummaries"
                | "fastMode"
                | "ultracode"
                | "disableWorkflows"
                | "fastModePerSessionOptIn"
                | "autoCompactEnabled"
                | "idleCompaction"
                | "fileCheckpointingEnabled"
                | "respondToBashCommands"
                | "bashEditDiffEnabled"
                | "disableSideloadFlags"
                | "disableCommandPluginSources"
                | "isolatePeerMachines"
                | "skipAutoPermissionPrompt"
                | "skipDangerousModePermissionPrompt"
                | "workflowKeywordTriggerEnabled"
                | "allowManagedHooksOnly"
                | "allowManagedPermissionRulesOnly" => Value::Bool(value.as_bool()?),
                "autoCompactWindow" if value == "auto" || value.as_u64().is_some() => value,
                "cleanupPeriodDays" => Value::from(value.as_u64()?),
                "bashOutputMaxChars" => Value::from(value.as_u64()?),
                "env" => {
                    let vars = value
                        .as_object()?
                        .keys()
                        .map(|name| (name.clone(), json!("[redacted]")))
                        .collect();
                    Value::Object(vars)
                }
                "permissions" => Value::Object(public_permissions(value.as_object()?)),
                "modelSettings" => {
                    let models = value
                        .as_object()?
                        .iter()
                        .filter_map(|(model, settings)| {
                            let mut preferences = settings.as_object()?.clone();
                            preferences.retain(|key, _| {
                                matches!(
                                    key.as_str(),
                                    "effortLevel" | "maxEffortLevel" | "autoCompactWindow"
                                )
                            });
                            Some((model.clone(), Value::Object(public_settings(preferences))))
                        })
                        .collect();
                    Value::Object(models)
                }
                "enabledPlugins" => {
                    let plugins = value
                        .as_object()?
                        .iter()
                        .filter(|(_, enabled)| enabled.is_boolean())
                        .map(|(id, enabled)| (id.clone(), enabled.clone()))
                        .collect();
                    Value::Object(plugins)
                }
                _ => return None,
            };
            Some((key, value))
        })
        .collect()
}

fn public_permissions(permissions: &Map<String, Value>) -> Map<String, Value> {
    permissions
        .iter()
        .filter_map(|(key, value)| {
            let value = match key.as_str() {
                "defaultMode" => json!(
                    value
                        .as_str()?
                        .parse::<noa_code_tools::ClaudePermissionMode>()
                        .ok()?
                        .name()
                ),
                "allow" | "ask" | "deny" => {
                    let rules = value
                        .as_array()?
                        .iter()
                        .filter_map(|entry| {
                            let rule = entry.as_str()?;
                            Some(match rule.split_once('(') {
                                Some((tool, _)) => json!(format!("{tool}([redacted])")),
                                None => json!(rule),
                            })
                        })
                        .collect();
                    Value::Array(rules)
                }
                _ => return None,
            };
            Some((key.clone(), value))
        })
        .collect()
}
