use std::path::{Path, PathBuf};

use noa_code_tools::PermissionRules;
use serde_json::{Value, json};

use super::{component, git, hosted, local_marketplace, plugin_id};

#[cfg(test)]
mod tests;

pub(in crate::plugins) struct MarketplaceDocument {
    pub(in crate::plugins) manifest: Value,
    pub(super) root: Option<PathBuf>,
    pub(super) checkout: Option<PathBuf>,
}

pub(in crate::plugins) fn marketplace_document(
    registry_root: &Path,
    registration: &Value,
    rules: &PermissionRules,
) -> Result<Option<MarketplaceDocument>, String> {
    let registry_root = registration[crate::plugins::SEED_DIR_FIELD]
        .as_str()
        .map(Path::new)
        .unwrap_or(registry_root);
    let metadata = &registration["source"];
    let (root, manifest, checkout) = match metadata["source"].as_str() {
        Some("file" | "directory") => {
            let source = metadata["path"]
                .as_str()
                .map(Path::new)
                .ok_or("Missing local marketplace source path")?;
            let (root, manifest) = local_marketplace(source, rules)?;
            (Some(root), manifest, None)
        }
        Some("url") => (
            None,
            hosted::cached_document(registry_root, registration, rules)?,
            None,
        ),
        Some("git" | "github") => {
            let registry = registry_root
                .canonicalize()
                .map_err(|error| format!("Cannot resolve plugin registry: {error}"))?;
            let checkout = registration["installLocation"]
                .as_str()
                .map(Path::new)
                .filter(|location| location.is_absolute() && rules.permits_context_file(location))
                .ok_or("Cannot read the recorded Git marketplace checkout")?
                .canonicalize()
                .map_err(|error| format!("Cannot open Git marketplace checkout: {error}"))?;
            if !checkout.starts_with(registry.join("marketplaces")) || !checkout.is_dir() {
                return Err("Git marketplace checkout escapes the marketplace cache".into());
            }
            let (root, manifest) = git_marketplace_document(&checkout, metadata, rules)?;
            (Some(root), manifest, Some(checkout))
        }
        _ => return Ok(None),
    };
    check_declared_marketplace_name(registration, &manifest)?;
    Ok(Some(MarketplaceDocument {
        manifest,
        root,
        checkout,
    }))
}

pub(in crate::plugins) fn check_declared_marketplace_name(
    registration: &Value,
    manifest: &Value,
) -> Result<(), String> {
    if let Some(name) = registration["managedName"].as_str()
        && marketplace_name(manifest)? != name
    {
        return Err(
            "Marketplace name in the manifest differs from its managed settings key".into(),
        );
    }
    Ok(())
}

pub(super) fn git_marketplace_document(
    checkout: &Path,
    source: &Value,
    rules: &PermissionRules,
) -> Result<(PathBuf, Value), String> {
    if let Some(name) = source.get(git::DIRECT_MARKETPLACE) {
        let name = name
            .as_str()
            .filter(|name| component(name))
            .ok_or("Invalid direct Git marketplace name")?;
        let manifest = checkout.join(".claude-plugin/plugin.json");
        if !rules.permits_context_file(&manifest) {
            return Err("Cannot read the Git plugin manifest".into());
        }
        let bytes = crate::settings::read_file(&manifest, Some(checkout))
            .map_err(|error| format!("Cannot read the Git plugin manifest: {error}"))?;
        let contents: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid Git plugin manifest at line {}", error.line()))?;
        let plugin = contents["name"]
            .as_str()
            .filter(|name| component(name))
            .ok_or("Git plugin manifest needs a valid plugin name")?;
        return Ok((
            checkout.to_owned(),
            json!({"name":name,"plugins":[{"name":plugin,"source":"./"}]}),
        ));
    }
    let Some(path) = source.get("path") else {
        return local_marketplace(checkout, rules);
    };
    let path = path
        .as_str()
        .ok_or("Invalid Git marketplace manifest path")?;
    let relative = Path::new(path);
    if path.is_empty()
        || path.contains('\\')
        || relative.components().any(|component| {
            !matches!(
                component,
                std::path::Component::CurDir | std::path::Component::Normal(_)
            ) || component.as_os_str() == ".git"
        })
    {
        return Err("Invalid Git marketplace manifest path".into());
    }
    let requested = checkout.join(relative);
    if !rules.permits_context_file(&requested) {
        return Err("Cannot read Git marketplace manifest".into());
    }
    let path = requested
        .canonicalize()
        .map_err(|error| format!("Cannot open Git marketplace manifest: {error}"))?;
    if !path.starts_with(checkout) || path.starts_with(checkout.join(".git")) || !path.is_file() {
        return Err("Git marketplace manifest must be a file inside the checkout".into());
    }
    local_marketplace(&path, rules)
}

pub(super) fn marketplace_name(document: &Value) -> Result<&str, String> {
    let name = document["name"]
        .as_str()
        .filter(|name| component(name) && plugin_id(&format!("entry@{name}")).is_some())
        .filter(|name| *name != "anthropic-plugin-directory")
        .ok_or("Invalid or reserved marketplace name")?;
    if !document["plugins"].is_array() {
        return Err("Marketplace manifest must declare a plugins array".into());
    }
    Ok(name)
}
