use std::collections::BTreeMap;

use serde_json::{Map, Value};

use super::Settings;

#[derive(Clone, Default)]
pub(super) struct TelemetrySettings {
    pub(super) user_env: BTreeMap<String, String>,
    pub(super) repo_disable_env: BTreeMap<String, String>,
    pub(super) flag_env: BTreeMap<String, String>,
    pub(super) managed_env: BTreeMap<String, String>,
    pub(super) headers_helper: Option<String>,
    pub(super) managed_headers_helper: Option<String>,
}

impl Settings {
    pub(crate) fn telemetry_opted_out(&self) -> bool {
        let lookup = |key: &str| {
            self.telemetry
                .as_deref()
                .and_then(|t| t.managed_env.get(key).or_else(|| t.flag_env.get(key)))
                .cloned()
                .or_else(|| std::env::var(key).ok())
                .or_else(|| {
                    self.telemetry
                        .as_deref()
                        .and_then(|t| t.user_env.get(key))
                        .cloned()
                })
                .or_else(|| self.configured_environment(key).map(str::to_owned))
        };
        crate::telemetry::config::telemetry_opted_out(
            lookup(crate::telemetry::config::DISABLE_TELEMETRY).as_deref(),
            lookup(crate::telemetry::config::DO_NOT_TRACK).as_deref(),
        )
    }

    pub(crate) fn telemetry_config(
        &self,
        interactive: bool,
    ) -> crate::telemetry::config::TelemetryConfig {
        let mut process = BTreeMap::new();
        for (key, value) in std::env::vars() {
            if crate::telemetry::config::is_telemetry_env_key(&key)
                || matches!(
                    key.as_str(),
                    "TRACEPARENT"
                        | "TRACESTATE"
                        | "CLAUDE_CODE_ACCOUNT_UUID"
                        | "CLAUDE_CODE_ACCOUNT_ID"
                        | "CLAUDE_CODE_REMOTE_SESSION_ID"
                        | "CLAUDE_CODE_ENTRYPOINT"
                )
            {
                process.insert(key, value);
            }
        }
        let stored = self.telemetry.as_deref();
        crate::telemetry::config::TelemetryEnvSource {
            managed: stored.map(|t| t.managed_env.clone()).unwrap_or_default(),
            managed_headers_helper: stored.and_then(|t| t.managed_headers_helper.clone()),
            flag: stored.map(|t| t.flag_env.clone()).unwrap_or_default(),
            process,
            repo_disable_only: stored
                .map(|t| t.repo_disable_env.clone())
                .unwrap_or_default(),
            user: stored.map(|t| t.user_env.clone()).unwrap_or_default(),
            headers_helper: stored.and_then(|t| t.headers_helper.clone()),
            interactive,
        }
        .build()
    }

    pub(crate) fn managed_settings_snapshot(
        &self,
    ) -> (Vec<&'static str>, &'static str, Option<Map<String, Value>>) {
        let (_, layers) = self.managed_plugins.configuration();
        let has_parent = self.managed_plugins.applied_parent().is_some();
        let has_admin = !self.managed_plugins.admin_layers().is_empty();
        let mut sources = Vec::new();
        if has_admin {
            sources.push("file");
        }
        if has_parent {
            sources.push("parent");
        }
        let behavior = layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("managedSourcesBehavior").and_then(Value::as_str))
            .map_or("first-wins", |v| {
                if v == "merge" { "merge" } else { "first-wins" }
            });
        let mut merged = Map::new();
        for layer in layers.iter() {
            for (k, v) in layer {
                merged.insert(k.clone(), v.clone());
            }
        }
        let resolved = (!merged.is_empty()).then_some(merged);
        (sources, behavior, resolved)
    }
}

impl Settings {
    pub(super) fn record_telemetry(
        &mut self,
        layer: &Map<String, Value>,
        source: &str,
        repo_settings: bool,
    ) {
        if let Some(helper) = layer
            .get(crate::telemetry::config::OTEL_HEADERS_HELPER_SETTING)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            let telemetry = self.telemetry.get_or_insert_default();
            if source == "managed settings" {
                telemetry.managed_headers_helper = Some(helper.to_owned());
            } else {
                telemetry.headers_helper = Some(helper.to_owned());
            }
        }
        if let Some(env) = layer.get("env").and_then(Value::as_object) {
            for (key, value) in env {
                let Some(text) = value.as_str() else {
                    continue;
                };
                if !crate::telemetry::config::is_telemetry_env_key(key) {
                    continue;
                }
                if source == "managed settings" {
                    self.telemetry
                        .get_or_insert_default()
                        .managed_env
                        .insert(key.clone(), text.to_owned());
                } else if source == "--settings" {
                    self.telemetry
                        .get_or_insert_default()
                        .flag_env
                        .insert(key.clone(), text.to_owned());
                } else if repo_settings {
                    if crate::telemetry::config::is_repo_disable_only_key(key)
                        && crate::telemetry::config::allow_in_repo_settings(key, Some(text))
                    {
                        self.telemetry
                            .get_or_insert_default()
                            .repo_disable_env
                            .insert(key.clone(), text.to_owned());
                    }
                } else {
                    self.telemetry
                        .get_or_insert_default()
                        .user_env
                        .insert(key.clone(), text.to_owned());
                }
            }
        }
    }
}
