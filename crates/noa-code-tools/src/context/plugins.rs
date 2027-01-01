use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value};

use super::{checked_context_file, read_context};
use crate::permissions::SkillMarketplace;
use crate::{PermissionRules, plugin_monitors};

mod components;
mod discovery;
mod inventory;
mod loading;
mod manifest;
mod markdown;
mod mcp;
#[cfg(test)]
mod tests;
mod user_config;

pub use inventory::{PluginPromptCost, PluginPromptInventory};
pub(super) use markdown::expand_plugin_markdown;

pub(super) const MANIFEST: &str = ".claude-plugin/plugin.json";
pub const PLUGIN_COMPONENTS: &[&str] = &[
    "SKILL.md",
    "skills",
    "commands",
    "agents",
    "hooks",
    ".mcp.json",
    ".lsp.json",
    "output-styles",
    "workflows",
    "themes",
    "monitors",
    "bin",
];

#[derive(Clone)]
pub struct LocalPlugin {
    pub(super) name: String,
    display_name: Option<String>,
    id: Option<String>,
    pub(super) skill_marketplace: Option<Arc<SkillMarketplace>>,
    version: Option<String>,
    description: Option<String>,
    default_enabled: bool,
    pub(super) adopted_from_skills: bool,
    project_skill_plugin: bool,
    pub(super) root: PathBuf,
    pub(super) skills: Vec<PathBuf>,
    pub(super) commands: Vec<PathBuf>,
    pub(super) named_commands: BTreeMap<String, PluginCommand>,
    pub(super) agents: Vec<PathBuf>,
    output_styles: Vec<PathBuf>,
    theme_paths: Vec<PathBuf>,
    theme_issues: Vec<String>,
    bin_path: Option<PathBuf>,
    monitors: Vec<plugin_monitors::Definition>,
    monitor_error: Option<String>,
    hooks: Map<String, Value>,
    mod_modules: Vec<PathBuf>,
    mcp_servers: Map<String, Value>,
    mcp_server_order: Vec<String>,
    lsp_servers: Map<String, Value>,
    dependencies: Option<Value>,
    user_config: user_config::UserConfig,
}

pub struct InlinePlugin {
    pub name: String,
    pub version: String,
    pub root: PathBuf,
    pub enabled: bool,
    pub error: Option<String>,
}

pub struct InlinePluginFailure {
    pub id: String,
    pub root: PathBuf,
    pub error: String,
    pub missing: bool,
}

pub struct PluginDiscovery {
    pub active: Vec<LocalPlugin>,
    pub listed: Vec<InlinePlugin>,
    pub errors: Vec<String>,
    pub failures: Vec<InlinePluginFailure>,
}

struct PluginManifest<'a> {
    name: String,
    version: Option<String>,
    default_enabled: bool,
    fields: Map<String, Value>,
    raw: Option<String>,
    supplemental: Option<&'a Value>,
    scoped_skills: bool,
    marketplace_error: Option<String>,
}

#[derive(Clone)]
pub(super) struct PluginCommand {
    pub source: CommandSource,
    pub description: Option<String>,
    pub argument_hint: Option<String>,
    pub model: Option<String>,
}

#[derive(Clone)]
pub(super) enum CommandSource {
    File(PathBuf),
    Inline(Arc<str>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestCommand {
    source: Option<String>,
    content: Option<String>,
    description: Option<String>,
    argument_hint: Option<String>,
    model: Option<String>,
}

impl LocalPlugin {
    pub fn manifest_activation(root: &Path, rules: &PermissionRules) -> io::Result<(String, bool)> {
        let manifest = PluginManifest::load(&root.canonicalize()?, None, rules)?;
        Ok((manifest.name, manifest.default_enabled))
    }

    pub fn is_project_skill_plugin(&self) -> bool {
        self.project_skill_plugin
    }

    pub(super) fn contains(&self, path: &Path) -> bool {
        path.canonicalize()
            .is_ok_and(|path| path.starts_with(&self.root))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn display_name(&self) -> &str {
        self.display_name.as_deref().unwrap_or(&self.name)
    }

    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub fn marketplace_source(&self) -> Option<(&str, &Value)> {
        self.skill_marketplace
            .as_ref()
            .map(|marketplace| (marketplace.name.as_str(), &marketplace.source))
    }

    pub fn with_id(mut self, id: String) -> Self {
        self.id = Some(id);
        self
    }

    pub fn with_skill_marketplace(
        mut self,
        name: &str,
        source: &Value,
        canonical_path: Option<String>,
    ) -> Self {
        self.skill_marketplace = Some(Arc::new(SkillMarketplace {
            name: name.to_owned(),
            source: source.clone(),
            canonical_path,
        }));
        self
    }

    pub fn version(&self) -> Option<&str> {
        self.version.as_deref()
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn default_enabled(&self) -> bool {
        self.default_enabled
    }

    pub fn hooks(&self) -> &Map<String, Value> {
        &self.hooks
    }

    pub fn mod_modules(&self) -> &[PathBuf] {
        &self.mod_modules
    }

    pub fn mcp_servers(&self) -> &Map<String, Value> {
        &self.mcp_servers
    }

    pub fn mcp_servers_in_order(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.mcp_server_order
            .iter()
            .map(|name| (name.as_str(), &self.mcp_servers[name]))
    }

    pub fn lsp_servers(&self) -> &Map<String, Value> {
        &self.lsp_servers
    }

    pub fn dependencies(&self) -> Option<&Value> {
        self.dependencies.as_ref()
    }

    pub fn user_config_fields(&self) -> &Map<String, Value> {
        self.user_config.fields()
    }

    pub fn user_config_values(&self) -> &Map<String, Value> {
        self.user_config.values()
    }

    pub fn user_config_strings(&self) -> BTreeMap<String, String> {
        self.user_config.strings()
    }

    pub(super) fn markdown_user_config(&self) -> BTreeMap<String, String> {
        self.user_config.markdown_strings()
    }

    pub fn apply_user_config(&mut self, settings: &Map<String, Value>) {
        self.user_config.apply(settings);
    }

    pub fn validate_public_option(&self, key: &str, value: &Value) -> Result<(), &'static str> {
        self.user_config.validate_public(key, value)
    }

    pub fn output_styles(&self) -> &[PathBuf] {
        &self.output_styles
    }

    pub fn theme_paths(&self) -> &[PathBuf] {
        &self.theme_paths
    }

    pub fn theme_issues(&self) -> &[String] {
        &self.theme_issues
    }

    pub(crate) fn bin_path(&self) -> Option<&Path> {
        self.bin_path.as_deref()
    }

    pub fn monitors(&self) -> &[plugin_monitors::Definition] {
        &self.monitors
    }

    pub fn monitor_error(&self) -> Option<&str> {
        self.monitor_error.as_deref()
    }
}

#[derive(Clone, Copy)]
enum PluginSource {
    Standard,
    PersonalSkills,
    ProjectSkills,
}
