use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::PermissionRules;
use crate::context::checked_context_file;

use super::components::{monitor_components, paths, theme_components};
use super::manifest::{optional_object, parse_command_map};
use super::mcp::{json_components, mcp_components};
use super::user_config;
use super::{LocalPlugin, PluginCommand, PluginManifest, PluginSource};

impl LocalPlugin {
    pub fn load_installed(root: &Path, name: &str, rules: &PermissionRules) -> io::Result<Self> {
        Self::load_marketplace(root, name, None, rules, false)
    }

    pub fn declared_mcp_servers(root: &Path, rules: &PermissionRules) -> io::Result<Vec<String>> {
        let root = root.canonicalize()?;
        let manifest = PluginManifest::load(&root, None, rules)?;
        Ok(
            mcp_components(&root, manifest.raw.as_deref(), rules, false)?
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
        )
    }

    pub fn load_installed_hooks(
        root: &Path,
        name: &str,
        rules: &PermissionRules,
    ) -> io::Result<Self> {
        Self::load_marketplace(root, name, None, rules, true)
    }

    pub fn load_marketplace(
        root: &Path,
        name: &str,
        entry: Option<&Value>,
        rules: &PermissionRules,
        hooks_only: bool,
    ) -> io::Result<Self> {
        let manifest = PluginManifest::load_with_entry(root, Some(name), rules, entry)?;
        if let Some(error) = manifest.marketplace_error {
            return Err(io::Error::new(ErrorKind::InvalidData, error));
        }
        if !hooks_only {
            return Self::open(root, manifest, rules, PluginSource::Standard, false);
        }
        let hooks = manifest.hooks(root, rules)?;
        let mod_modules = mod_modules(root, rules)?;
        let user_config = user_config::UserConfig::parse(manifest.fields.get("userConfig"))?;
        Ok(Self {
            name: manifest.name,
            display_name: None,
            id: None,
            skill_marketplace: None,
            version: manifest.version,
            description: None,
            default_enabled: manifest.default_enabled,
            adopted_from_skills: false,
            project_skill_plugin: false,
            root: root.to_owned(),
            skills: Vec::new(),
            commands: Vec::new(),
            named_commands: BTreeMap::new(),
            agents: Vec::new(),
            output_styles: Vec::new(),
            theme_paths: Vec::new(),
            theme_issues: Vec::new(),
            bin_path: None,
            monitors: Vec::new(),
            monitor_error: None,
            hooks,
            mod_modules,
            mcp_servers: Map::new(),
            mcp_server_order: Vec::new(),
            lsp_servers: Map::new(),
            dependencies: None,
            user_config,
        })
    }

    pub fn marketplace_release_metadata(
        root: &Path,
        name: &str,
        entry: &Value,
        rules: &PermissionRules,
    ) -> io::Result<(Option<String>, bool, Option<Value>)> {
        let manifest = PluginManifest::load_with_entry(root, Some(name), rules, Some(entry))?;
        if manifest.marketplace_error.is_some() {
            return Ok((
                manifest.version,
                manifest.default_enabled,
                manifest.fields.get("dependencies").cloned(),
            ));
        }
        let plugin = Self::open(root, manifest, rules, PluginSource::Standard, false)?;
        Ok((plugin.version, plugin.default_enabled, plugin.dependencies))
    }

    pub fn manifest_description(
        root: &Path,
        name: &str,
        rules: &PermissionRules,
    ) -> io::Result<Option<String>> {
        let manifest = PluginManifest::load(root, Some(name), rules)?;
        Ok(manifest
            .fields
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    pub(super) fn open(
        root: &Path,
        manifest: PluginManifest<'_>,
        rules: &PermissionRules,
        source: PluginSource,
        skip_mcp: bool,
    ) -> io::Result<Self> {
        let field = |key| manifest.fields.get(key);
        let supplemental = |key| manifest.supplemental.and_then(|entry| entry.get(key));

        let skills = manifest.skill_directories(root)?;
        let hooks = manifest.hooks(root, rules)?;
        let mod_modules = mod_modules(root, rules)?;
        let mut mcp_servers = Map::new();
        let mut mcp_server_order = Vec::new();
        let project_skill_plugin = matches!(source, PluginSource::ProjectSkills);
        if !skip_mcp {
            for (name, value) in
                mcp_components(root, manifest.raw.as_deref(), rules, project_skill_plugin)?
            {
                if !mcp_servers.contains_key(&name) {
                    mcp_server_order.push(name.clone());
                }
                mcp_servers.insert(name, value);
            }
        }
        let mut lsp_servers = Map::new();
        for servers in json_components(root, ".lsp.json", "lspServers", field("lspServers"), rules)?
        {
            lsp_servers.extend(servers);
        }
        let (commands, named_commands) = manifest.command_components(root)?;
        let output_styles = manifest.component_paths(root, "outputStyles", "output-styles")?;
        let theme_config = field("experimental")
            .and_then(|experimental| experimental.get("themes"))
            .or_else(|| field("themes"))
            .or_else(|| {
                supplemental("experimental").and_then(|experimental| experimental.get("themes"))
            })
            .or_else(|| supplemental("themes"));
        let (theme_paths, theme_issues) = theme_components(root, theme_config);
        let bin = root.join("bin");
        let bin_path = bin.canonicalize().ok().filter(|path| {
            path != root
                && path.starts_with(root)
                && path.is_dir()
                && rules.permits_context_file(&bin)
                && rules.permits_context_file(path)
        });
        let (monitors, monitor_error) = match monitor_components(root, &manifest.fields, rules) {
            Ok(monitors) => (monitors, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let agents = manifest.component_paths(root, "agents", "agents")?;
        let dependencies = field("dependencies").cloned();
        let user_config = user_config::UserConfig::parse(field("userConfig"))?;
        let display_name = field("displayName")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let description = field("description")
            .and_then(Value::as_str)
            .map(str::to_owned);
        Ok(Self {
            name: manifest.name,
            display_name,
            id: None,
            skill_marketplace: None,
            version: manifest.version,
            description,
            default_enabled: manifest.default_enabled,
            adopted_from_skills: !matches!(source, PluginSource::Standard),
            project_skill_plugin,
            root: root.to_owned(),
            skills,
            commands,
            named_commands,
            agents,
            output_styles,
            theme_paths,
            theme_issues,
            bin_path,
            monitors,
            monitor_error,
            hooks,
            mod_modules,
            mcp_servers,
            mcp_server_order,
            lsp_servers,
            dependencies,
            user_config,
        })
    }
}

fn mod_modules(root: &Path, rules: &PermissionRules) -> io::Result<Vec<PathBuf>> {
    let file = root.join("hooks/hooks.json");
    let Some(document) = optional_object(root, &file, rules)? else {
        return Ok(Vec::new());
    };
    let Some(modules) = document.get("modules") else {
        return Ok(Vec::new());
    };
    let invalid = || {
        io::Error::new(
            ErrorKind::InvalidData,
            "plugin hooks.json modules must be a list of relative paths",
        )
    };
    modules
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|module| {
            let relative = module.as_str().ok_or_else(invalid)?;
            let path = root.join("hooks").join(relative);
            checked_context_file(root, &path, rules).ok_or_else(|| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    format!("plugin hooks module {relative} is not a file inside the plugin"),
                )
            })
        })
        .collect()
}

impl PluginManifest<'_> {
    fn supplemental_field(&self, key: &str) -> Option<&Value> {
        self.supplemental.and_then(|entry| entry.get(key))
    }

    fn skill_directories(&self, root: &Path) -> io::Result<Vec<PathBuf>> {
        let field = self.fields.get("skills");
        let supplemental = self.supplemental_field("skills");
        let mut skills = Vec::new();
        let default_skills = root.join("skills");
        if !self.scoped_skills {
            if default_skills.is_dir() {
                skills.push(default_skills);
            } else if field.is_none() && supplemental.is_none() && root.join("SKILL.md").is_file() {
                skills.push(root.to_owned());
            }
        }
        skills.extend(paths(root, "skills", field)?);
        skills.extend(paths(root, "skills", supplemental)?);
        Ok(skills)
    }

    fn command_components(
        &self,
        root: &Path,
    ) -> io::Result<(Vec<PathBuf>, BTreeMap<String, PluginCommand>)> {
        let mut commands = Vec::new();
        let mut named_commands = BTreeMap::new();
        for config in [
            self.fields.get("commands"),
            self.supplemental_field("commands"),
        ]
        .into_iter()
        .flatten()
        {
            match config {
                Value::Object(entries) => named_commands.extend(parse_command_map(root, entries)?),
                _ => commands.extend(paths(root, "commands", Some(config))?),
            }
        }
        if self.fields.get("commands").is_none() {
            commands.push(root.join("commands"));
        }
        Ok((commands, named_commands))
    }
}
