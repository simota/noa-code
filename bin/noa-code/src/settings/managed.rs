use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{fs, io};

use noa_code_agent::InstructionSources;
use noa_code_tools::{FilePermissions, ManagedMonitorNetwork, PermissionRules};
use serde_json::{Map, Value};

mod helper;
mod loading;
mod marketplaces;
pub(super) mod parent;
mod plugins;
mod sources;
pub(crate) use helper::{refresh as refresh_policy_helpers, refresh_due as policy_helper_due};
use loading::permission_lock;
use marketplaces::MarketplacePolicy;
pub(crate) use parent::ParentSettings;

pub(crate) const DIRECTORY: &str = if cfg!(target_os = "macos") {
    "/Library/Application Support/ClaudeCode"
} else {
    "/etc/claude-code"
};

pub(crate) fn layers(directory: &Path) -> io::Result<Vec<Map<String, Value>>> {
    layers_with(directory, sources::windows_directory(directory).as_deref())
}

fn layers_with(directory: &Path, windows: Option<&Path>) -> io::Result<Vec<Map<String, Value>>> {
    let file = match windows {
        Some(windows) => sources::wsl_chain(file_layers(windows)?, || file_layers(directory))?,
        None => file_layers(directory)?,
    };
    sources::combine(vec![sources::mdm_source(directory)?, file])
}

fn file_layers(directory: &Path) -> io::Result<Vec<Map<String, Value>>> {
    layer_paths(directory)?
        .iter()
        .map(|path| read_layer(path).map_err(|error| file_error(path, error)))
        .collect()
}

pub(crate) fn layer_paths(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    let base = directory.join("managed-settings.json");
    match fs::symlink_metadata(&base) {
        Ok(_) => paths.push(base),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(file_error(&base, error)),
    }
    let drop_ins = directory.join("managed-settings.d");
    match fs::read_dir(&drop_ins) {
        Ok(entries) => {
            let mut fragments = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|error| file_error(&drop_ins, error))?;
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| !name.starts_with('.') && name.ends_with(".json"))
                {
                    fragments.push(entry.path());
                }
            }
            fragments.sort();
            paths.extend(fragments);
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(file_error(&drop_ins, error)),
    }
    Ok(paths)
}

fn read_layer(path: &Path) -> io::Result<Map<String, Value>> {
    let bytes = super::read_file(path, None)?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn file_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Customization {
    Skills,
    Agents,
    Hooks,
    Mcp,
}

impl Customization {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "skills" => Self::Skills,
            "agents" => Self::Agents,
            "hooks" => Self::Hooks,
            "mcp" => Self::Mcp,
            _ => return None,
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct PluginPolicy {
    directory: PathBuf,
    layers: Arc<[Map<String, Value>]>,
    parent: Option<Arc<ParentSettings>>,
    parent_applied: bool,
    marketplaces: MarketplacePolicy,
    declared_marketplaces: BTreeMap<String, MarketplaceDeclaration>,
    suggestion_marketplaces: BTreeSet<String>,
    enabled_plugins: BTreeMap<String, bool>,
    plugin_configs: BTreeMap<String, Map<String, Value>>,
    renamed_plugins: BTreeMap<String, Option<String>>,
    disable_sideload_flags: bool,
    locked_customization: BTreeSet<Customization>,
    global_customization_lock: bool,
}

fn managed_mcp_entry(entry: &Value) -> Result<(), &'static str> {
    let entry = entry.as_object().ok_or("the entry must be an object")?;
    if !matches!(
        entry.get("type").and_then(Value::as_str),
        Some("http" | "sse")
    ) {
        return Err("type must be \"http\" or \"sse\"");
    }
    let url = entry
        .get("url")
        .and_then(Value::as_str)
        .ok_or("url is required")?;
    if !reqwest::Url::parse(url).is_ok_and(|url| url.scheme() == "https") {
        return Err("url must be an https:// URL");
    }
    if entry.get("headers").is_some_and(|headers| {
        !headers
            .as_object()
            .is_some_and(|headers| headers.values().all(Value::is_string))
    }) {
        return Err("headers must be an object of strings");
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct MarketplaceDeclaration {
    pub source: Value,
    pub auto_update: Option<bool>,
}

pub(super) fn collect_plugin_options(
    target: &mut BTreeMap<String, Map<String, Value>>,
    layer: &Map<String, Value>,
) {
    if let Some(configs) = layer.get("pluginConfigs").and_then(Value::as_object) {
        for (id, config) in configs {
            if let Some(options) = config.get("options").and_then(Value::as_object) {
                target
                    .entry(id.to_owned())
                    .or_default()
                    .extend(options.clone());
            }
        }
    }
}

impl PluginPolicy {
    pub(super) fn configuration(&self) -> (&Path, Arc<[Map<String, Value>]>) {
        (&self.directory, self.layers.clone())
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(super) fn only_managed_permission_rules(&self) -> bool {
        permission_lock(&self.layers)
    }

    pub(super) fn only_managed_hooks(&self) -> bool {
        let admin_locked = self
            .admin_layers()
            .iter()
            .rev()
            .find_map(|layer| layer.get("allowManagedHooksOnly")?.as_bool())
            .unwrap_or(false);
        admin_locked
            || self
                .applied_parent()
                .and_then(|layer| layer.get("allowManagedHooksOnly"))
                .and_then(Value::as_bool)
                == Some(true)
    }

    pub(crate) fn command_plugin_sources_disabled(&self) -> bool {
        if let Some(disabled) = self
            .admin_layers()
            .iter()
            .rev()
            .find_map(|layer| layer.get("disableCommandPluginSources")?.as_bool())
        {
            return disabled;
        }
        if self
            .admin_layers()
            .iter()
            .rev()
            .find_map(|layer| layer.get("allowManagedHooksOnly")?.as_bool())
            .unwrap_or(false)
        {
            return true;
        }
        self.applied_parent()
            .and_then(|layer| layer.get("disableCommandPluginSources"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    pub(crate) fn marketplace_headers_helper_blocked(&self, marketplace: Option<&str>) -> bool {
        if !self.command_plugin_sources_disabled() {
            return false;
        }
        !marketplace.is_some_and(|name| self.declared_marketplaces.contains_key(name))
    }

    pub(super) fn applied_parent(&self) -> Option<&Map<String, Value>> {
        self.parent_applied.then(|| &self.layers[0])
    }

    pub(super) fn admin_layers(&self) -> &[Map<String, Value>] {
        &self.layers[usize::from(self.parent_applied)..]
    }

    pub(crate) fn allowed_providers(&self) -> Option<Vec<String>> {
        let mut providers: Option<Vec<String>> = None;
        for layer in self.admin_layers() {
            let Some(entries) = layer.get("allowedProviders") else {
                continue;
            };
            let list = providers.get_or_insert_with(Vec::new);
            for entry in entries.as_array().into_iter().flatten() {
                let entry = entry
                    .as_str()
                    .map_or_else(|| entry.to_string(), str::to_owned);
                if !list.contains(&entry) {
                    list.push(entry);
                }
            }
        }
        providers
    }

    pub(crate) fn managed_environment(&self, key: &str) -> Option<String> {
        self.admin_layers()
            .iter()
            .rev()
            .find_map(|layer| layer.get("env")?.get(key)?.as_str().map(str::to_owned))
    }

    pub(super) fn mcp_allowlist_locked(&self) -> bool {
        self.admin_layers().iter().any(|layer| {
            layer
                .get("allowManagedMcpServersOnly")
                .and_then(Value::as_bool)
                == Some(true)
        })
    }

    pub(crate) fn managed_mcp_servers(&self) -> Map<String, Value> {
        let mut servers = Map::new();
        for layer in self.admin_layers() {
            let Some(entries) = layer.get("managedMcpServers") else {
                continue;
            };
            let Some(entries) = entries.as_object() else {
                eprintln!(
                    "noa-code: Ignoring managedMcpServers: it must be an object keyed by server name"
                );
                continue;
            };
            for (name, entry) in entries {
                match managed_mcp_entry(entry) {
                    Ok(()) => {
                        servers.insert(name.clone(), entry.clone());
                    }
                    Err(reason) => {
                        eprintln!("noa-code: Ignoring managed MCP server {name:?}: {reason}")
                    }
                }
            }
        }
        servers
    }

    pub(crate) fn plugin_trust_message(&self) -> Option<&str> {
        self.admin_layers()
            .iter()
            .rev()
            .find_map(|layer| layer.get("pluginTrustMessage")?.as_str())
            .map(str::trim)
            .filter(|message| !message.is_empty())
    }

    pub(super) fn claude_md(&self) -> Option<&str> {
        self.admin_layers()
            .iter()
            .rev()
            .find_map(|layer| layer.get("claudeMd")?.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
    }

    pub(super) fn forced_plugins(&self) -> BTreeSet<String> {
        self.enabled_plugins
            .iter()
            .filter(|(_, enabled)| **enabled)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(crate) fn monitor_network(&self) -> io::Result<ManagedMonitorNetwork> {
        let policy = self.reload()?;
        let admin = policy.admin_layers();
        let admin_locked = admin.iter().rev().find_map(|layer| {
            layer
                .get("sandbox")?
                .get("network")?
                .get("allowManagedDomainsOnly")?
                .as_bool()
        }) == Some(true);
        let mut network = ManagedMonitorNetwork::default();
        if let Some(parent) = policy.applied_parent() {
            let mut parent = parent.clone();
            if admin_locked {
                if let Some(permissions) =
                    parent.get_mut("permissions").and_then(Value::as_object_mut)
                {
                    permissions.remove("allow");
                }
                if let Some(network) = parent
                    .get_mut("sandbox")
                    .and_then(|sandbox| sandbox.get_mut("network"))
                    .and_then(Value::as_object_mut)
                {
                    network.remove("allowedDomains");
                }
            }
            network.add_settings(&Value::Object(parent));
        }
        for layer in admin {
            network.add_settings(&Value::Object(layer.clone()));
        }
        Ok(network)
    }

    pub(super) fn apply_permissions(
        &self,
        cwd: &Path,
        rules: &PermissionRules,
    ) -> Result<(), &'static str> {
        let layers = self
            .layers
            .iter()
            .enumerate()
            .map(|(index, layer)| {
                let anchor = if index == 0 && self.parent_applied {
                    cwd
                } else {
                    &self.directory
                };
                FilePermissions::compile(cwd, anchor, false, layer, &Map::new())
            })
            .collect::<Result<_, _>>()?;
        rules.replace_managed_permissions(
            self.only_managed_permission_rules(),
            self.locks(Customization::Hooks),
            layers,
            Some(self.skill_marketplace_policy()),
        );
        Ok(())
    }

    pub(crate) fn model_pricing(&self) -> crate::usage_view::Pricing {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("modelPricing"))
            .map_or_else(
                crate::usage_view::Pricing::default,
                crate::usage_view::Pricing::from_managed,
            )
    }

    pub(crate) fn mod_order(&self) -> Option<crate::mods::ModOrder> {
        let managed = self
            .admin_layers()
            .iter()
            .any(|layer| layer.values().any(|value| !value.is_null()))
            || (!self.directory.as_os_str().is_empty()
                && self.directory.join("managed-mcp.json").exists());
        let list = |key| {
            self.admin_layers()
                .iter()
                .rev()
                .find_map(|layer| crate::mods::ModOrder::lists(layer, key))
                .unwrap_or_default()
        };
        managed.then(|| crate::mods::ModOrder {
            managed: true,
            prepend: list(crate::mods::PREPEND_PLUGINS),
            append: list(crate::mods::APPEND_PLUGINS),
        })
    }

    pub(crate) fn locks(&self, surface: Customization) -> bool {
        self.global_customization_lock || self.locked_customization.contains(&surface)
    }

    pub(crate) fn mcp_sources(&self, sources: InstructionSources) -> InstructionSources {
        if self.locks(Customization::Mcp) {
            InstructionSources::default()
        } else {
            sources
        }
    }
}

#[cfg(test)]
mod tests;
