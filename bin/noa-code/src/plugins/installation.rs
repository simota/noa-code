use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use noa_code_agent::InstructionSources;
use noa_code_tools::{InlinePluginFailure, project_root};
use serde_json::{Map, Value, json};

use super::{WriteScope, command, manage, plugin_id};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Scope {
    User,
    Project,
    Local,
    Managed,
    Session,
}

impl Scope {
    pub(super) fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "user" => Self::User,
            "project" => Self::Project,
            "local" => Self::Local,
            "managed" => Self::Managed,
            _ => return None,
        })
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
            Self::Managed => "managed",
            Self::Session => "session",
        }
    }
}

pub(super) struct Installation {
    pub(super) scope: Scope,
    pub(super) version: String,
    pub(super) install_path: PathBuf,
    pub(super) project_path: Option<PathBuf>,
    pub(super) installed_at: Option<String>,
    pub(super) last_updated: Option<String>,
    pub(super) managed_enabled_by: Option<BTreeMap<String, String>>,
    pub(super) command_source: Option<command::CommandSourceRecord>,
}

impl Installation {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        let scope = Scope::parse(value["scope"].as_str()?)?;
        let managed_enabled_by = if scope == Scope::Managed {
            value.get("managedEnabledBy").map(|owners| {
                owners
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(id, namespace)| {
                        Some((id.clone(), namespace.as_str()?.to_owned()))
                    })
                    .collect()
            })
        } else {
            None
        };
        let command_source = value
            .get("commandSource")
            .and_then(command::CommandSourceRecord::from_json);
        Some(Self {
            scope,
            version: value["version"].as_str()?.into(),
            install_path: value["installPath"].as_str()?.into(),
            project_path: value["projectPath"].as_str().map(PathBuf::from),
            installed_at: value["installedAt"].as_str().map(str::to_owned),
            last_updated: value["lastUpdated"].as_str().map(str::to_owned),
            managed_enabled_by,
            command_source,
        })
    }

    pub(super) fn applies(&self, cwd: &Path, sources: InstructionSources) -> bool {
        let project_matches = || {
            self.project_path
                .as_ref()
                .and_then(|path| path.canonicalize().ok())
                .is_some_and(|project| project == project_root(cwd) || project == cwd)
        };
        match self.scope {
            Scope::User | Scope::Managed => true,
            Scope::Project => sources.project && project_matches(),
            Scope::Local => sources.local && project_matches(),
            Scope::Session => false,
        }
    }

    pub(super) fn managed_allows(
        &self,
        id: &str,
        policy: &crate::settings::managed::PluginPolicy,
        marketplaces: &Map<String, Value>,
    ) -> bool {
        self.scope != Scope::Managed
            || self
                .managed_enabled(id, policy, marketplaces)
                .unwrap_or_else(|| policy.plugin_state(id) == Some(true))
    }

    pub(super) fn managed_enabled(
        &self,
        id: &str,
        policy: &crate::settings::managed::PluginPolicy,
        marketplaces: &Map<String, Value>,
    ) -> Option<bool> {
        let owners = self.managed_enabled_by.as_ref()?;
        Some(policy.plugin_state(id).unwrap_or_else(|| {
            owners.iter().any(|(owner, namespace)| {
                let Some((_, market)) = plugin_id(owner) else {
                    return false;
                };
                let Some(registration) = marketplaces.get(market) else {
                    return false;
                };
                policy.plugin_state(owner) == Some(true)
                    && manage::cache_market(market, registration) == namespace
                    && policy.check_marketplace(market, Some(registration)).is_ok()
            })
        }))
    }
}

pub(super) struct Entry {
    pub(super) id: String,
    pub(super) install: Installation,
    pub(super) enabled: bool,
    pub(super) locked: bool,
    pub(super) errors: Vec<String>,
    pub(super) read_from_folder: Option<PathBuf>,
    pub(super) folder_version: Option<String>,
}

pub(crate) struct InstalledPlugin {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub writable: bool,
    pub update_scope: Option<WriteScope>,
    pub(crate) install_path: PathBuf,
}

pub(super) fn failed_inline_json(failure: &InlinePluginFailure) -> Value {
    let path = failure.root.to_string_lossy();
    let detail = if failure.missing {
        json!({"type":"path-not-found","component":"commands","path":path})
    } else {
        json!({"type":"generic-error","path":path})
    };
    json!({
        "id": failure.id,
        "version": "unknown",
        "scope": Scope::Session.label(),
        "enabled": false,
        "installPath": path,
        "errors": [failure.error],
        "errorDetails": [detail],
    })
}

impl Entry {
    pub(super) fn json(&self) -> Value {
        let mut value = json!({
            "id": self.id,
            "scope": self.install.scope.label(),
            "version": self.install.version,
            "enabled": self.enabled,
            "installPath": self.install.install_path.to_string_lossy(),
        });
        let optional = [
            (
                "projectPath",
                json!(
                    self.install
                        .project_path
                        .as_deref()
                        .map(Path::to_string_lossy)
                ),
            ),
            ("installedAt", json!(self.install.installed_at)),
            ("lastUpdated", json!(self.install.last_updated)),
            (
                "readFromFolder",
                json!(self.read_from_folder.as_deref().map(Path::to_string_lossy)),
            ),
            ("folderVersion", json!(self.folder_version)),
        ];
        value
            .as_object_mut()
            .expect("plugin listing object")
            .extend(
                optional
                    .into_iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| (key.into(), value)),
            );
        if !self.errors.is_empty() {
            value["errors"] = json!(self.errors);
        }
        value
    }
}
