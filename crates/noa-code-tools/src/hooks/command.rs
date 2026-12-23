use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use super::{HookOnce, PeerSocketEnvironment, matches_event, matches_hook_condition};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
pub struct CommandHook {
    pub(super) command: String,
    pub(super) args: Option<Vec<String>>,
    pub(super) shell: Option<Shell>,
    pub(super) timeout: Option<u64>,
    #[serde(rename = "async", default)]
    background: bool,
    #[serde(rename = "asyncRewake", default)]
    pub(super) async_rewake: bool,
    #[serde(rename = "onFailure")]
    pub(super) on_failure: Option<String>,
    #[serde(rename = "if")]
    condition: Option<String>,
    #[serde(skip)]
    pub(super) plugin: Option<PluginHookPaths>,
    #[serde(skip)]
    once: Option<HookOnce>,
    #[serde(skip)]
    pub(super) environment_exclusions: &'static [&'static str],
    #[serde(skip)]
    pub(super) peer_socket: PeerSocketEnvironment,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct PluginHookPaths {
    pub(super) root: PathBuf,
    pub(super) project: PathBuf,
    pub(super) user_config: Arc<BTreeMap<String, String>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Shell {
    Bash,
    PowerShell,
}

impl CommandHook {
    pub fn matching(groups: &Value, matcher: &str) -> impl Iterator<Item = Self> {
        groups
            .as_array()
            .into_iter()
            .flatten()
            .filter(move |group| matches_event(group["matcher"].as_str().unwrap_or(""), matcher))
            .flat_map(Self::configured)
    }

    pub fn configured(group: &Value) -> impl Iterator<Item = Self> {
        Self::configured_for_tools(group).filter(|hook| hook.condition.is_none())
    }

    pub fn configured_for_tools(group: &Value) -> impl Iterator<Item = Self> {
        group["hooks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Self::from_config)
    }

    pub fn from_config(value: &Value) -> Option<Self> {
        if value["type"] != "command" || value.get("if").is_some_and(Value::is_null) {
            return None;
        }
        let hook: Self = serde_json::from_value(value.clone()).ok()?;
        (!hook.command.trim().is_empty()).then_some(hook)
    }

    pub fn same_command(&self, other: &Self) -> bool {
        self.command_identity() == other.command_identity()
    }

    pub fn command_fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.command_identity().hash(&mut hasher);
        hasher.finish()
    }

    fn command_identity(&self) -> impl Hash + Eq + '_ {
        let shell = self.shell.filter(|_| self.args.is_none());
        (
            &self.command,
            &self.args,
            &self.condition,
            &self.plugin,
            shell,
            self.environment_exclusions,
        )
    }

    pub fn with_once(mut self, once: Option<HookOnce>) -> Self {
        self.once = once;
        self
    }

    pub fn with_environment_exclusions(mut self, names: &'static [&'static str]) -> Self {
        self.environment_exclusions = names;
        self
    }

    pub fn with_peer_socket(mut self, environment: PeerSocketEnvironment) -> Self {
        self.peer_socket = environment;
        self
    }

    pub fn once(&self) -> Option<&HookOnce> {
        self.once.as_ref()
    }

    pub fn with_plugin(self, root: &Path, project: &Path) -> Self {
        self.with_plugin_options(root, project, Arc::default())
    }

    pub fn with_plugin_options(
        mut self,
        root: &Path,
        project: &Path,
        user_config: Arc<BTreeMap<String, String>>,
    ) -> Self {
        self.plugin = Some(PluginHookPaths {
            root: root.to_owned(),
            project: project.to_owned(),
            user_config,
        });
        self
    }

    pub fn matches_tool_condition(
        &self,
        tool: &str,
        input: &Value,
        cwd: &Path,
        source: &Path,
    ) -> bool {
        matches_hook_condition(self.condition.as_deref(), tool, input, cwd, source)
    }

    pub fn background(&self) -> bool {
        self.background && !self.async_rewake
    }

    pub fn async_rewake(&self) -> bool {
        self.async_rewake
    }

    pub fn runs_in_background(&self) -> bool {
        self.background || self.async_rewake
    }
}
