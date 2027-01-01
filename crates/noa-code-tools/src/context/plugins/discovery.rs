use std::collections::BTreeSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use crate::PermissionRules;

use super::{
    InlinePlugin, InlinePluginFailure, LocalPlugin, MANIFEST, PLUGIN_COMPONENTS, PluginDiscovery,
    PluginManifest, PluginSource,
};

impl LocalPlugin {
    pub fn discover(
        directories: &[PathBuf],
        rules: &PermissionRules,
        enabled: impl Fn(&str, bool) -> bool,
    ) -> (Vec<Self>, Vec<String>) {
        let (plugins, _, errors) = Self::discover_inline(directories, rules, enabled);
        (plugins, errors)
    }

    pub fn discover_inline(
        directories: &[PathBuf],
        rules: &PermissionRules,
        enabled: impl Fn(&str, bool) -> bool,
    ) -> (Vec<Self>, Vec<InlinePlugin>, Vec<String>) {
        Self::discover_inline_with_mcp(directories, rules, enabled, &BTreeSet::new())
    }

    pub fn discover_inline_with_mcp(
        directories: &[PathBuf],
        rules: &PermissionRules,
        enabled: impl Fn(&str, bool) -> bool,
        skip_mcp: &BTreeSet<PathBuf>,
    ) -> (Vec<Self>, Vec<InlinePlugin>, Vec<String>) {
        let discovered = Self::inspect_inline_with_mcp(directories, rules, enabled, skip_mcp);
        (discovered.active, discovered.listed, discovered.errors)
    }

    pub fn inspect_inline_with_mcp(
        directories: &[PathBuf],
        rules: &PermissionRules,
        enabled: impl Fn(&str, bool) -> bool,
        skip_mcp: &BTreeSet<PathBuf>,
    ) -> PluginDiscovery {
        Self::discover_with(
            directories,
            rules,
            enabled,
            PluginSource::Standard,
            skip_mcp,
        )
    }

    pub fn discover_skills_directory(
        directories: &[PathBuf],
        rules: &PermissionRules,
        project: bool,
        enabled: impl Fn(&str, bool) -> bool,
    ) -> (Vec<Self>, Vec<InlinePlugin>, Vec<String>) {
        let source = if project {
            PluginSource::ProjectSkills
        } else {
            PluginSource::PersonalSkills
        };
        let discovered = Self::discover_with(directories, rules, enabled, source, &BTreeSet::new());
        (discovered.active, discovered.listed, discovered.errors)
    }

    fn discover_with(
        directories: &[PathBuf],
        rules: &PermissionRules,
        enabled: impl Fn(&str, bool) -> bool,
        source: PluginSource,
        skip_mcp: &BTreeSet<PathBuf>,
    ) -> PluginDiscovery {
        let mut plugins = Vec::new();
        let mut listed = Vec::new();
        let mut errors = Vec::new();
        let mut failures = Vec::new();
        let mut names = BTreeSet::new();
        for (index, directory) in directories.iter().enumerate() {
            match plugin_roots(directory) {
                Ok(roots) => {
                    let multiple_roots = roots.len() > 1;
                    for (root_index, root) in roots.into_iter().enumerate() {
                        let manifest = match PluginManifest::load(&root, None, rules) {
                            Ok(manifest) => manifest,
                            Err(error) => {
                                errors.push(format!("{}: {error}", root.display()));
                                if matches!(source, PluginSource::Standard) {
                                    let id = if multiple_roots {
                                        format!("inline[{index}][{root_index}]")
                                    } else {
                                        format!("inline[{index}]")
                                    };
                                    failures.push(invalid_manifest(id, root, &error));
                                }
                                continue;
                            }
                        };
                        let active = enabled(&manifest.name, manifest.default_enabled);
                        let mut entry = InlinePlugin {
                            name: manifest.name.clone(),
                            version: manifest.version.clone().unwrap_or_else(|| "unknown".into()),
                            root: root.clone(),
                            enabled: active,
                            error: None,
                        };
                        if active {
                            entry.error = match Self::open(
                                &root,
                                manifest,
                                rules,
                                source,
                                skip_mcp.contains(directory),
                            ) {
                                Ok(plugin) if names.insert(plugin.name.clone()) => {
                                    plugins.push(plugin);
                                    None
                                }
                                Ok(plugin) => {
                                    Some(format!("plugin name {:?} is already loaded", plugin.name))
                                }
                                Err(error) => Some(error.to_string()),
                            };
                            if let Some(error) = &entry.error {
                                errors.push(format!("{}: {error}", root.display()));
                            }
                        }
                        listed.push(entry);
                    }
                }
                Err(error) => {
                    errors.push(format!("{}: {error}", directory.display()));
                    if matches!(source, PluginSource::Standard) {
                        failures.push(unreadable_directory(index, directory, &error));
                    }
                }
            }
        }
        PluginDiscovery {
            active: plugins,
            listed,
            errors,
            failures,
        }
    }
}

fn invalid_manifest(id: String, root: PathBuf, error: &io::Error) -> InlinePluginFailure {
    InlinePluginFailure {
        id,
        error: format!(
            "Failed to load plugin: Plugin {} has an invalid manifest file at {}. Validation errors: {error}",
            root.file_name().unwrap_or_default().to_string_lossy(),
            root.join(MANIFEST).display(),
        ),
        root,
        missing: false,
    }
}

fn unreadable_directory(
    index: usize,
    directory: &PathBuf,
    error: &io::Error,
) -> InlinePluginFailure {
    let root = std::path::absolute(directory).unwrap_or_else(|_| directory.clone());
    let missing = error.kind() == ErrorKind::NotFound;
    let error = if missing {
        format!("Path not found: {}", root.display())
    } else {
        format!("Failed to load plugin: {error}")
    };
    InlinePluginFailure {
        id: format!("inline[{index}]"),
        root,
        error,
        missing,
    }
}

fn plugin_roots(path: &Path) -> io::Result<Vec<PathBuf>> {
    let root = path.canonicalize()?;
    if !root.is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "plugin path must be a directory",
        ));
    }
    if root.join(MANIFEST).symlink_metadata().is_ok()
        || PLUGIN_COMPONENTS
            .iter()
            .any(|component| root.join(component).exists())
    {
        return Ok(vec![root]);
    }
    let mut children = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        let child = entry.path();
        if child.join(MANIFEST).symlink_metadata().is_ok() {
            children.push(child);
        }
    }
    children.sort();
    Ok(children)
}
