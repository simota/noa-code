use super::host;
use std::collections::{BTreeMap, BTreeSet};

use super::config::TelemetryConfig;
use super::otlp::KeyValue;
use super::{SCOPE_VERSION, TelemetryInner};

impl TelemetryInner {
    pub(super) fn standard_attributes(&self, is_event_or_span: bool) -> Vec<KeyValue> {
        let mut attrs = Vec::new();
        let mut built_in_keys = BTreeSet::new();
        let mut push_builtin = |key: &str, value: String| {
            built_in_keys.insert(key.to_owned());
            attrs.push(KeyValue::str(key, value));
        };

        push_builtin("user.id", self.user_id.clone());
        if self.config.include_session_id {
            let sid = self
                .session_id
                .read()
                .expect("telemetry session id")
                .clone();
            push_builtin("session.id", sid);
            if let Some(remote_id) = &self.config.remote_session_id {
                push_builtin("ccr.session.id", remote_id.clone());
            }
        }
        if self.config.include_version {
            push_builtin("app.version", SCOPE_VERSION.to_owned());
        }
        if self.config.include_entrypoint {
            push_builtin("app.entrypoint", self.config.entrypoint.clone());
        }
        if self.config.include_account_uuid {
            if let Some(uuid) = &self.config.account_uuid {
                push_builtin("user.account_uuid", uuid.clone());
            }
            if let Some(id) = &self.config.account_id {
                push_builtin("user.account_id", id.clone());
            }
        }
        if let Some(term) = &self.terminal_type {
            push_builtin("terminal.type", term.clone());
        }

        if self.config.include_repository {
            let mut vcs_map: BTreeMap<String, String> = BTreeMap::new();
            if let Some(repo) = &self.repository {
                vcs_map.insert("vcs.repository.url.full".into(), repo.url_full.clone());
                if let Some(owner) = &repo.owner {
                    vcs_map.insert("vcs.owner.name".into(), owner.clone());
                }
                vcs_map.insert("vcs.repository.name".into(), repo.name.clone());
                if let Some(provider) = &repo.provider {
                    vcs_map.insert("vcs.provider.name".into(), provider.clone());
                }
            }
            for (k, v) in &self.config.resource_attributes {
                if k.starts_with("vcs.") {
                    vcs_map.insert(k.clone(), v.clone());
                }
            }
            for (k, v) in vcs_map {
                push_builtin(&k, v);
            }
        }

        if self.config.include_resource_attributes {
            for (k, v) in &self.config.resource_attributes {
                if k.starts_with("vcs.") && self.config.include_repository {
                    continue;
                }
                if !built_in_keys.contains(k) {
                    attrs.push(KeyValue::str(k.clone(), v.clone()));
                }
            }
        }

        if is_event_or_span
            && let Some(prompt_id) = self
                .active_trace
                .read()
                .expect("active trace")
                .prompt_id
                .clone()
        {
            attrs.push(KeyValue::str("prompt.id", prompt_id));
        }
        attrs
    }
}

pub(super) fn build_resource_attributes(config: &TelemetryConfig) -> Vec<KeyValue> {
    let os_type = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let host_arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    let mut attrs = vec![
        KeyValue::str("service.name", "claude-code"),
        KeyValue::str("service.version", SCOPE_VERSION),
        KeyValue::str("os.type", os_type),
        KeyValue::str("host.arch", host_arch),
    ];
    if config.resource_include_host {
        let info = host::detect();
        if let Some(name) = info.name {
            attrs.push(KeyValue::str("host.name", name));
        }
        if let Some(id) = info.id {
            attrs.push(KeyValue::str("host.id", id));
        }
    }
    for (k, v) in &config.resource_attributes {
        attrs.push(KeyValue::str(k.clone(), v.clone()));
    }
    attrs
}
