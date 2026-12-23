use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use noa_code_tools::PermissionRules;
use serde_json::Value;

use super::manage;

#[cfg(test)]
mod tests;

pub(super) fn local_marketplace(
    source: &Path,
    rules: &PermissionRules,
) -> Result<(PathBuf, Value), String> {
    let (root, document, _) = read_local_marketplace(source, rules)?;
    Ok((root, document))
}

pub(super) fn read_local_marketplace(
    source: &Path,
    rules: &PermissionRules,
) -> Result<(PathBuf, Value, PathBuf), String> {
    if !source.is_absolute() || !rules.permits_context_file(source) {
        return Err("Cannot read the registered local marketplace path".into());
    }
    let source = source
        .canonicalize()
        .map_err(|error| format!("Cannot open the local marketplace: {error}"))?;
    let (root, manifest) = if source.is_dir() {
        let manifest = source.join(".claude-plugin/marketplace.json");
        (source.clone(), manifest)
    } else if source.is_file() {
        let directory = source.parent().expect("marketplace manifest directory");
        let root = if directory.ends_with(".claude-plugin") {
            directory.parent().expect("marketplace directory")
        } else {
            directory
        };
        (root.to_owned(), source.clone())
    } else {
        return Err("Invalid local marketplace source".into());
    };
    if !rules.permits_context_file(&manifest) {
        return Err("Cannot read the local marketplace manifest".into());
    }
    let bytes = crate::settings::read_file(&manifest, Some(&root))
        .map_err(|error| format!("Cannot read the local marketplace manifest: {error}"))?;
    let document: Value = serde_json::from_slice(&bytes).map_err(|error| {
        format!(
            "Invalid local marketplace manifest at line {}",
            error.line()
        )
    })?;
    Ok((root, document, source))
}

pub(super) struct LocalMarketplacePlugin {
    pub(super) directory: Option<PathBuf>,
    pub(super) source: PathBuf,
    pub(super) entry: Value,
}

pub(super) fn local_marketplace_plugin(
    registration: &Value,
    name: &str,
    rules: &PermissionRules,
) -> Result<Option<LocalMarketplacePlugin>, String> {
    let metadata = &registration["source"];
    if !matches!(metadata["source"].as_str(), Some("file" | "directory")) {
        return Ok(None);
    }
    let source = metadata["path"]
        .as_str()
        .map(Path::new)
        .ok_or("Missing local marketplace source path")?;
    let (root, document, source) = read_local_marketplace(source, rules)?;
    manage::check_declared_marketplace_name(registration, &document)?;
    let entry = marketplace_entry(&document, name)?;
    let directory = relative_plugin_directory(&root, &document, entry, rules)?;
    Ok(Some(LocalMarketplacePlugin {
        directory,
        source,
        entry: entry.clone(),
    }))
}

pub(super) fn marketplace_entry<'a>(document: &'a Value, name: &str) -> Result<&'a Value, String> {
    document["plugins"]
        .as_array()
        .and_then(|plugins| plugins.iter().find(|entry| entry["name"] == name))
        .ok_or_else(|| format!("Plugin {name} is missing from the marketplace"))
}

pub(super) fn marketplace_plugin_path<'a>(
    source: &'a str,
    plugin_root: Option<&str>,
) -> Result<Cow<'a, str>, &'static str> {
    let relative = |path: &str| {
        !path.is_empty()
            && !path.contains('\\')
            && Path::new(path)
                .components()
                .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    };
    if !relative(source) {
        return Err("Local marketplace plugin source escapes its marketplace");
    }
    if source == "." || source.starts_with("./") {
        return Ok(Cow::Borrowed(source));
    }
    if !source.as_bytes()[0].is_ascii_alphanumeric()
        || source.contains("..")
        || !source
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err("Local plugin sources must start with \"./\" or use metadata.pluginRoot");
    }
    let parent = plugin_root
        .map(|parent| parent.trim_end_matches('/'))
        .map(|parent| parent.strip_prefix("./").unwrap_or(parent))
        .filter(|parent| {
            relative(parent)
                && !parent.contains(':')
                && (*parent == "." || parent.split('/').all(|part| !matches!(part, "" | ".")))
        })
        .ok_or("Bare plugin sources require metadata.pluginRoot to be a relative path inside the marketplace")?;
    Ok(Cow::Owned(if parent == "." {
        format!("./{source}")
    } else {
        format!("./{parent}/{source}")
    }))
}

pub(super) fn relative_plugin_directory(
    root: &Path,
    document: &Value,
    entry: &Value,
    rules: &PermissionRules,
) -> Result<Option<PathBuf>, String> {
    let Some(source) = entry["source"].as_str() else {
        return Ok(None);
    };
    let relative = marketplace_plugin_path(source, document["metadata"]["pluginRoot"].as_str())?;
    let requested = root.join(relative.as_ref());
    if !rules.permits_context_file(&requested) {
        return Err("Cannot read the local marketplace plugin directory".into());
    }
    let path = requested
        .canonicalize()
        .map_err(|error| format!("Cannot open the local marketplace plugin: {error}"))?;
    if !path.starts_with(root) || !path.is_dir() {
        return Err("Local marketplace plugin needs a directory inside its marketplace".into());
    }
    Ok(Some(path))
}
