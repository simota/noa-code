use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::{SMALL_MODEL_PINS, SettingsLayer, managed, object, read_file};
use crate::api_key_helper::TTL_ENV;
use crate::providers::{
    ANTHROPIC_API_KEY, ANTHROPIC_AUTH_TOKEN, ANTHROPIC_BASE_URL, ANTHROPIC_CUSTOM_HEADERS,
    GATEWAY_ROUTE_ENV, cloud_gateway_environment, live_cloud_environment, same_gateway_destination,
};

const GATEWAY_ENV: [&str; 5] = [
    ANTHROPIC_BASE_URL,
    ANTHROPIC_API_KEY,
    ANTHROPIC_AUTH_TOKEN,
    ANTHROPIC_CUSTOM_HEADERS,
    TTL_ENV,
];
pub(super) const GCP_AUTH_REFRESH: &str = "gcpAuthRefresh";
pub(super) const AWS_AUTH_REFRESH: &str = "awsAuthRefresh";
pub(super) const AWS_CREDENTIAL_EXPORT: &str = "awsCredentialExport";

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct GatewaySettings {
    env: Map<String, Value>,
    pub(crate) helper: Option<String>,
    pub(crate) gcp_auth_refresh: Option<String>,
    pub(crate) aws_auth_refresh: Option<String>,
    pub(crate) aws_credential_export: Option<String>,
}

impl GatewaySettings {
    pub(crate) fn value(&self, key: &str) -> Option<&str> {
        self.env.get(key)?.as_str()
    }

    pub(crate) fn merge(
        &mut self,
        layer: &Map<String, Value>,
        host_managed: bool,
        include_helper: bool,
    ) {
        if let Some(env) = layer.get("env").and_then(Value::as_object) {
            for (key, value) in env {
                if value.is_string()
                    && (key == TTL_ENV
                        || !host_managed
                            && (GATEWAY_ENV.contains(&key.as_str())
                                || cloud_gateway_environment(key)
                                || SMALL_MODEL_PINS.contains(&key.as_str())))
                {
                    self.env.insert(key.clone(), value.clone());
                }
            }
        }
        if include_helper && let Some(value) = layer.get("apiKeyHelper") {
            self.helper = setting_command(value);
        }
    }

    pub(crate) fn with_environment(&self, changes: &[(&str, Option<String>)]) -> Self {
        let mut changed = self.clone();
        for (key, value) in changes {
            match value {
                Some(value) => changed.env.insert((*key).into(), value.clone().into()),
                None => changed.env.remove(*key),
            };
        }
        changed
    }

    pub(super) fn merge_auth_commands(&mut self, layer: &Map<String, Value>) {
        for (key, command) in [
            (GCP_AUTH_REFRESH, &mut self.gcp_auth_refresh),
            (AWS_AUTH_REFRESH, &mut self.aws_auth_refresh),
            (AWS_CREDENTIAL_EXPORT, &mut self.aws_credential_export),
        ] {
            if let Some(value) = layer.get(key) {
                *command = setting_command(value);
            }
        }
    }

    pub(crate) fn inherit_environment(&mut self, previous: &Self) {
        for &key in GATEWAY_ROUTE_ENV {
            if let Some(value) = previous.env.get(key) {
                self.env.entry(key).or_insert_with(|| value.clone());
            }
        }
        let same_destination = same_gateway_destination(self, previous);
        for (key, value) in &previous.env {
            if key == TTL_ENV
                || same_destination
                    && !live_cloud_environment(key)
                    && !SMALL_MODEL_PINS.contains(&key.as_str())
            {
                self.env.entry(key).or_insert_with(|| value.clone());
            }
        }
    }
}

fn setting_command(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .map(str::to_owned)
}

pub(super) struct Sources {
    files: Vec<(PathBuf, Option<PathBuf>)>,
    flag_file: Option<PathBuf>,
    inline_flag: Option<Map<String, Value>>,
    managed: PathBuf,
    config_files: super::config_changes::Files,
}

impl Sources {
    pub(super) fn new<'a>(
        layers: impl Iterator<Item = SettingsLayer<'a>>,
        flag: Option<&(OsString, Map<String, Value>)>,
        managed: &Path,
        config_files: super::config_changes::Files,
    ) -> Self {
        let (flag_file, inline_flag) = match flag {
            Some((argument, _)) if Path::new(argument).is_absolute() => {
                (Some(PathBuf::from(argument)), None)
            }
            Some((_, layer)) => (None, Some(layer.clone())),
            None => (None, None),
        };
        Self {
            files: layers
                .map(|layer| (layer.path, layer.root.map(Path::to_owned)))
                .collect(),
            flag_file,
            inline_flag,
            managed: managed.to_owned(),
            config_files,
        }
    }

    pub(super) fn value(
        &self,
        key: &str,
        inherited_personal: &mut Option<String>,
        include_workspace: bool,
    ) -> io::Result<Option<String>> {
        if !self.managed.as_os_str().is_empty()
            && let Some(value) = managed::layers(&self.managed)?
                .iter()
                .rev()
                .find_map(|layer| from_layer(layer, key))
        {
            return Ok(Some(value.to_owned()));
        }
        if let Some(value) = self
            .inline_flag
            .as_ref()
            .and_then(|layer| from_layer(layer, key))
        {
            return Ok(Some(value.to_owned()));
        }
        if let Some(path) = &self.flag_file
            && let Some(value) = read_value(path, None, key)?
        {
            return Ok(Some(value));
        }
        for (path, root) in self
            .files
            .iter()
            .rev()
            .filter(|(_, root)| include_workspace || root.is_none())
        {
            let value = self
                .read(path, root.as_deref())?
                .as_ref()
                .and_then(|layer| from_layer(layer, key))
                .map(str::to_owned);
            if root.is_none() && inherited_personal.is_some() {
                if value == *inherited_personal {
                    continue;
                }
                *inherited_personal = None;
            }
            if let Some(value) = value {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    pub(super) fn gateway(
        &self,
        include_workspace: bool,
        bare: bool,
        host_managed: bool,
        refresh_from_workspace: Option<bool>,
    ) -> io::Result<GatewaySettings> {
        let mut settings = GatewaySettings::default();
        for (path, root) in &self.files {
            let use_gateway = include_workspace || root.is_none();
            let use_refresh =
                refresh_from_workspace.is_some_and(|trusted| trusted || root.is_none());
            if (use_gateway || use_refresh)
                && let Some(layer) = self.read(path, root.as_deref())?
            {
                if use_gateway {
                    settings.merge(&layer, host_managed, !bare && !host_managed);
                }
                if use_refresh {
                    settings.merge_auth_commands(&layer);
                }
            }
        }
        if let Some(layer) = &self.inline_flag {
            settings.merge(layer, host_managed, bare || !host_managed);
            if refresh_from_workspace.is_some() {
                settings.merge_auth_commands(layer);
            }
        }
        if let Some(path) = &self.flag_file
            && let Some(layer) = read_layer(path, None)?
        {
            settings.merge(&layer, host_managed, bare || !host_managed);
            if refresh_from_workspace.is_some() {
                settings.merge_auth_commands(&layer);
            }
        }
        if !self.managed.as_os_str().is_empty() {
            for layer in managed::layers(&self.managed)? {
                settings.merge(&layer, host_managed, !bare && !host_managed);
                if refresh_from_workspace.is_some() {
                    settings.merge_auth_commands(&layer);
                }
            }
        }
        Ok(settings)
    }

    fn read(&self, path: &Path, root: Option<&Path>) -> io::Result<Option<Map<String, Value>>> {
        match self.config_files.applied(path) {
            Some(layer) => Ok(layer.map(|layer| (*layer).clone())),
            None => read_layer(path, root),
        }
    }
}

fn from_layer<'a>(layer: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    layer.get("env")?.get(key)?.as_str()
}

fn read_value(path: &Path, root: Option<&Path>, key: &str) -> io::Result<Option<String>> {
    Ok(read_layer(path, root)?
        .as_ref()
        .and_then(|layer| from_layer(layer, key))
        .map(str::to_owned))
}

fn read_layer(path: &Path, root: Option<&Path>) -> io::Result<Option<Map<String, Value>>> {
    let bytes = match read_file(path, root) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    object(&bytes)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid settings object"))
}
