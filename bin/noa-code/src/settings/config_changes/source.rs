use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_tools::{FilePermissions, PermissionRules};
use serde_json::{Map, Value};

use crate::settings::directory::watch::Stamp;
use crate::settings::local::LocalSettings;
use crate::settings::{PermissionFiles, local, object, read_file};

use super::Layer;

const HOOK_SETTINGS: &[&str] = &[
    "hooks",
    "statusLine",
    "disableAllHooks",
    "disableSkillShellExecution",
    "allowedHttpHookUrls",
    "httpHookAllowedEnvVars",
];

pub(super) struct Source {
    pub(super) path: PathBuf,
    pub(super) root: Option<PathBuf>,
    pub(super) name: &'static str,
    pub(super) trusted_hooks: bool,
}

impl Source {
    pub(super) fn hooks_changed(
        &self,
        previous: Option<&Map<String, Value>>,
        next: Option<&Map<String, Value>>,
    ) -> bool {
        let disabled = |layer: Option<&Map<String, Value>>, key| {
            layer
                .and_then(|layer| layer.get(key))
                .and_then(Value::as_bool)
                == Some(true)
        };
        if !self.trusted_hooks {
            return ["disableAllHooks", "disableSkillShellExecution"]
                .iter()
                .any(|&key| disabled(previous, key) != disabled(next, key));
        }
        HOOK_SETTINGS.iter().any(|&key| {
            previous.and_then(|layer| layer.get(key)) != next.and_then(|layer| layer.get(key))
        })
    }

    pub(super) fn read(&self, stamp: &Option<Stamp>) -> io::Result<Option<Layer>> {
        if stamp.is_none() {
            return Ok(None);
        }
        let bytes = read_file(&self.path, self.root.as_deref())?;
        object(&bytes)
            .map(|layer| Some(Arc::new(layer)))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid settings object"))
    }

    pub(super) fn apply_permissions(
        &self,
        cwd: &Path,
        permissions: &PermissionRules,
        files: &PermissionFiles,
        local: Option<&LocalSettings>,
        layer: Option<&Map<String, Value>>,
    ) -> io::Result<()> {
        let empty = Map::new();
        let layer = layer.unwrap_or(&empty);
        let root = self.root.as_deref();
        let local = local.filter(|local| self.path == local.root.join(local::FILE));
        let approved = if root.is_some() {
            files.approvals(&self.path, layer, local)?
        } else {
            Map::new()
        };
        let anchor = if root.is_some() {
            cwd
        } else {
            self.path.parent().expect("settings directory")
        };
        let rules = FilePermissions::compile_with_workspace_grants(
            cwd,
            anchor,
            root.is_some(),
            layer,
            &approved,
            root.is_some_and(|root| files.grants_workspace_settings(root, &self.path)),
        )
        .map_err(io::Error::other)?;
        permissions.update_file_permissions(self.path.clone(), rules);
        Ok(())
    }
}
