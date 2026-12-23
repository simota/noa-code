use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::config_files::global_config;
use super::policy;

pub(super) const PROJECT_ALLOW_ALL: &str = "enableAllProjectMcpServers";
pub(super) const PROJECT_APPROVED: &str = "enabledMcpjsonServers";
pub(super) const PROJECT_REJECTED: &str = "disabledMcpjsonServers";

#[derive(Clone, Default)]
pub(super) struct ProjectChoices {
    allow_all: bool,
    allowed: BTreeSet<String>,
    pub(super) denied: BTreeSet<String>,
}

#[derive(Clone, Default)]
pub struct ServerSettings {
    pub(super) choices: ProjectChoices,
    pub(super) admission: policy::Rules,
    pub(crate) skills_disabled: bool,
}

impl ServerSettings {
    pub(crate) fn allows_ide(&self, port: u16) -> bool {
        !self.choices.denied.contains("ide")
            && self.admission.allows(
                "ide",
                &json!({"type":"http","url":format!("http://127.0.0.1:{port}")}),
            )
    }

    pub(crate) fn add_admission(&mut self, layer: &Map<String, Value>, trusted: bool) {
        self.admission.add(layer, trusted);
    }

    pub fn add(&mut self, layer: &Map<String, Value>, trusted: bool) {
        self.add_admission(layer, trusted);
        self.choices.add(layer, trusted);
    }
}

impl ProjectChoices {
    pub(super) fn add(&mut self, layer: &Map<String, Value>, trusted: bool) {
        let values = |key| -> Vec<String> {
            layer
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        self.denied.extend(values(PROJECT_REJECTED));
        if trusted {
            self.allow_all |= layer.get(PROJECT_ALLOW_ALL) == Some(&Value::Bool(true));
            self.allowed.extend(values(PROJECT_APPROVED));
        }
    }

    pub(super) fn choice(&self, name: &str) -> Option<bool> {
        if self.denied.contains(name) {
            Some(false)
        } else if self.allow_all || self.allowed.contains(name) {
            Some(true)
        } else {
            None
        }
    }
}

pub(super) struct ProjectPreferences {
    pub(super) path: PathBuf,
    pub(super) project: PathBuf,
}

impl ProjectPreferences {
    pub(super) fn for_directory(cwd: &Path, config_home: Option<&Path>) -> Option<Self> {
        Some(Self {
            path: global_config(config_home)?,
            project: noa_code_tools::project_root(cwd).to_owned(),
        })
    }
}
