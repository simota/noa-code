use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;

use crate::api_key_helper::ApiKeyHelper;

use super::local::update_settings_file;
use super::model_environment::GatewaySettings;
use super::preferences::GlobalUiPreferences;
use super::{
    CUSTOM_MODEL_DESCRIPTION, CUSTOM_MODEL_NAME, CUSTOM_MODEL_OPTION, DISABLE_ATTACHMENTS,
    DISABLE_FILE_MENTIONS, DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL,
    ENABLE_BACKGROUND_PLUGIN_REFRESH, MODEL_CAPABILITY_ENV, PR_STATUS_FOOTER_ENABLED,
    RESPECT_GITIGNORE, SYNC_PLUGIN_INSTALL, SYNC_PLUGIN_INSTALL_TIMEOUT, Settings,
};

const DISABLE_NONESSENTIAL_TRAFFIC: &str = "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC";

fn disables_nonessential_traffic(value: Option<String>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

pub(crate) fn enabled_switch(value: &str) -> bool {
    noa_code_core::env::switch(value) == Some(true)
}

pub(crate) fn provider_managed_by_host() -> bool {
    std::env::var("CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST")
        .ok()
        .as_deref()
        .is_some_and(enabled_switch)
}

fn anthropic_connection_setting(key: &str) -> bool {
    crate::providers::cloud_gateway_environment(key)
        || matches!(
            key,
            crate::providers::ANTHROPIC_BASE_URL
                | crate::providers::ANTHROPIC_API_KEY
                | crate::providers::ANTHROPIC_CUSTOM_HEADERS
                | crate::providers::ANTHROPIC_AUTH_TOKEN
        )
}

fn host_manages_environment(key: &str) -> bool {
    (anthropic_connection_setting(key)
        || matches!(
            key,
            "ANTHROPIC_MODEL"
                | "ANTHROPIC_DEFAULT_MODEL"
                | "ANTHROPIC_SMALL_FAST_MODEL"
                | CUSTOM_MODEL_OPTION
                | CUSTOM_MODEL_NAME
                | CUSTOM_MODEL_DESCRIPTION
        )
        || model_metadata_environment(key)
        || key.starts_with("ANTHROPIC_DEFAULT_") && key.ends_with("_MODEL"))
        && provider_managed_by_host()
}

pub(super) fn model_metadata_environment(key: &str) -> bool {
    MODEL_CAPABILITY_ENV.iter().any(|model| {
        matches!(
            key.strip_prefix(model),
            Some("_SUPPORTED_CAPABILITIES" | "_NAME" | "_DESCRIPTION")
        )
    })
}

pub(crate) fn process_environment(key: &str) -> Option<String> {
    if cfg!(test) {
        None
    } else {
        std::env::var(key).ok()
    }
}

impl Settings {
    pub(crate) fn model_environment(&self, key: &str) -> Option<String> {
        self.configured_environment(key)
            .map(str::to_owned)
            .or_else(|| process_environment(key))
    }

    pub(crate) fn model_environment_reader(
        &self,
        key: &'static str,
    ) -> Option<impl FnMut() -> Option<String> + Send + use<>> {
        if host_manages_environment(key) {
            return None;
        }
        let sources = self.model_environment_sources.clone()?;
        let include_workspace = self.admits_workspace_environment(key);
        let mut inherited_personal = self
            .carried_extra_body
            .as_ref()
            .filter(|_| key == crate::providers::ANTHROPIC_EXTRA_BODY)
            .and(self.personal_layer)
            .and_then(|index| self.layers[index].get("env")?.get(key)?.as_str())
            .map(str::to_owned);
        Some(move || {
            sources
                .value(key, &mut inherited_personal, include_workspace)
                .ok()
                .flatten()
        })
    }

    pub(crate) fn nonessential_traffic_disabled(&self) -> bool {
        disables_nonessential_traffic(self.model_environment(DISABLE_NONESSENTIAL_TRAFFIC))
    }

    pub(crate) fn nonessential_traffic_monitor(&self) -> impl FnMut() -> bool + Send + use<> {
        let initial = self.model_environment(DISABLE_NONESSENTIAL_TRAFFIC);
        let mut reader = self.model_environment_reader(DISABLE_NONESSENTIAL_TRAFFIC);
        move || {
            disables_nonessential_traffic(match &mut reader {
                Some(read) => read().or_else(|| process_environment(DISABLE_NONESSENTIAL_TRAFFIC)),
                None => initial.clone(),
            })
        }
    }

    pub(crate) fn configured_extra_body(&self) -> Option<&str> {
        let key = crate::providers::ANTHROPIC_EXTRA_BODY;
        self.layers
            .iter()
            .enumerate()
            .rev()
            .filter(|(index, _)| {
                self.carried_extra_body.is_none() || self.personal_layer != Some(*index)
            })
            .find_map(|(_, layer)| layer.get("env")?.get(key)?.as_str())
    }

    pub(super) fn configured_environment(&self, key: &str) -> Option<&str> {
        if host_manages_environment(key) {
            return None;
        }
        self.layers
            .iter()
            .enumerate()
            .rev()
            .filter(|(index, _)| {
                self.admits_workspace_environment(key)
                    || !self.workspace_model_layers.contains(index)
            })
            .find_map(|(_, layer)| layer.get("env")?.get(key)?.as_str())
    }

    fn admits_workspace_environment(&self, key: &str) -> bool {
        self.trusted_workspace_gateway || !anthropic_connection_setting(key)
    }

    pub(crate) fn gateway_settings(&self) -> GatewaySettings {
        let host_managed = provider_managed_by_host();
        let refresh_from_workspace = self.gcp_refresh_trust(host_managed);
        let mut gateway = GatewaySettings::default();
        for (index, layer) in self.layers.iter().enumerate() {
            let workspace = self.workspace_model_layers.contains(&index);
            if self.trusted_workspace_gateway || !workspace {
                gateway.merge(layer, host_managed, self.mode.bare || !host_managed);
            }
            if refresh_from_workspace.is_some_and(|trusted| trusted || !workspace) {
                gateway.merge_auth_commands(layer);
            }
        }
        gateway
    }

    pub(crate) fn gateway_settings_source(
        &self,
    ) -> Option<impl Fn() -> io::Result<GatewaySettings> + Send + Sync + use<>> {
        let sources = self.model_environment_sources.clone()?;
        let include_workspace = self.trusted_workspace_gateway;
        let bare = self.mode.bare;
        let host_managed = provider_managed_by_host();
        let refresh_from_workspace = self.gcp_refresh_trust(host_managed);
        Some(move || {
            sources.gateway(
                include_workspace,
                bare,
                host_managed,
                refresh_from_workspace,
            )
        })
    }

    pub(crate) fn active_gateway_settings(&self) -> GatewaySettings {
        self.gateway_settings_source()
            .and_then(|read| read().ok())
            .unwrap_or_else(|| self.gateway_settings())
    }

    fn gcp_refresh_trust(&self, host_managed: bool) -> Option<bool> {
        (!self.mode.bare && !self.mode.safe && !self.mode.restricted && !host_managed)
            .then_some(self.trusted_workspace_hooks)
    }

    pub(crate) fn api_key_helper(&self) -> Option<Arc<ApiKeyHelper>> {
        if !self.mode.bare && provider_managed_by_host() {
            return None;
        }
        self.api_key_helpers
            .iter()
            .rev()
            .find(|(workspace, _)| !workspace || self.trusted_workspace_gateway)
            .and_then(|(_, helper)| helper.clone())
    }

    pub(crate) fn sync_plugin_install_timeout(&self) -> Option<Duration> {
        self.model_environment(SYNC_PLUGIN_INSTALL_TIMEOUT)
            .as_deref()
            .and_then(noa_code_core::env::number)
            .map(Duration::from_millis)
    }

    pub(crate) fn custom_headers_helper(
        &self,
    ) -> Option<Arc<crate::custom_headers_helper::CustomHeadersHelper>> {
        self.custom_headers_helper.clone()
    }

    pub(crate) fn sync_plugin_install(&self) -> bool {
        self.sync_plugin_install_from(std::env::var(SYNC_PLUGIN_INSTALL).ok().as_deref())
    }

    pub(crate) fn background_plugin_refresh_enabled(&self) -> bool {
        self.model_environment(ENABLE_BACKGROUND_PLUGIN_REFRESH)
            .as_deref()
            == Some("1")
    }

    pub(crate) fn official_marketplace_autoinstall_disabled(&self) -> bool {
        self.model_environment(DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL)
            .as_deref()
            == Some("1")
    }

    pub(crate) fn file_mentions_disabled(&self) -> bool {
        [DISABLE_FILE_MENTIONS, DISABLE_ATTACHMENTS]
            .into_iter()
            .any(|key| {
                self.configured_environment(key) == Some("1")
                    || std::env::var_os(key).is_some_and(|value| value == "1")
            })
    }

    pub(super) fn configured_respect_gitignore(&self) -> Option<bool> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get(RESPECT_GITIGNORE)?.as_bool())
    }

    pub(crate) fn respect_gitignore_preference(&self) -> (bool, bool) {
        self.configured_respect_gitignore().map_or_else(
            || {
                (
                    !self.global_ui.show_gitignored_files.load(Ordering::Relaxed),
                    false,
                )
            },
            |enabled| (enabled, true),
        )
    }

    pub(crate) fn save_respect_gitignore(&self, enabled: bool) -> io::Result<()> {
        self.save_global_boolean(RESPECT_GITIGNORE, enabled)?;
        self.global_ui
            .show_gitignored_files
            .store(!enabled, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn global_ui_preferences(&self) -> &Arc<GlobalUiPreferences> {
        &self.global_ui
    }

    pub(crate) fn save_pr_status_footer(&self, enabled: bool) -> io::Result<()> {
        self.save_global_boolean(PR_STATUS_FOOTER_ENABLED, enabled)?;
        self.global_ui
            .hide_pr_status_footer
            .store(!enabled, Ordering::Relaxed);
        Ok(())
    }

    pub(super) fn save_global_boolean(&self, key: &str, enabled: bool) -> io::Result<()> {
        let root = self
            .focus_config
            .as_deref()
            .and_then(Path::parent)
            .ok_or_else(|| io::Error::other("Global config is unavailable in this session."))?;
        update_settings_file(root, ".claude.json", |object| {
            object.insert(key.into(), Value::Bool(enabled));
            Ok(())
        })
    }

    pub(super) fn sync_plugin_install_from(&self, process_value: Option<&str>) -> bool {
        process_value.or_else(|| self.configured_environment(SYNC_PLUGIN_INSTALL)) == Some("1")
    }

    pub(crate) fn monitor_network_environment(&self, key: &str) -> Option<String> {
        std::env::var_os(key)
            .map(|value| value.to_string_lossy().into_owned())
            .or_else(|| self.monitor_network_environment.get(key).cloned())
    }
}
