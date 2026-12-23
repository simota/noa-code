use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use noa_code_tools::{LocalPlugin, PermissionRules};
use serde_json::{Map, Value};

use super::{
    Installation, command, component, local_marketplace_plugin, manage, marketplace_entry,
    plugin_id, read_registry,
};

pub(super) fn installed_plugin(
    roots: (&Path, &Path),
    id: &str,
    install: &Installation,
    known_markets: &Map<String, Value>,
    rules: &PermissionRules,
) -> Result<(LocalPlugin, bool), String> {
    installed_plugin_with(
        roots,
        id,
        install,
        known_markets,
        rules,
        &mut BTreeMap::new(),
        false,
    )
}

pub(super) fn installed_plugin_with(
    (root, cwd): (&Path, &Path),
    id: &str,
    install: &Installation,
    known_markets: &Map<String, Value>,
    rules: &PermissionRules,
    documents: &mut BTreeMap<String, Option<manage::MarketplaceDocument>>,
    hooks_only: bool,
) -> Result<(LocalPlugin, bool), String> {
    let (name, market) = plugin_id(id).ok_or("Expected a marketplace plugin ID")?;
    let registration = known_markets
        .get(market)
        .ok_or_else(|| format!("Marketplace {market} not found"))?;
    let local = local_marketplace_plugin(registration, name, rules)?;
    let source = local
        .as_ref()
        .and_then(|local| local.source.to_str())
        .map(str::to_owned);
    if let Some(local) = &local
        && let Some(path) = &local.directory
    {
        let plugin =
            LocalPlugin::load_marketplace(path, name, Some(&local.entry), rules, hooks_only)
                .map_err(|error| error.to_string())?
                .with_skill_marketplace(market, &registration["source"], source);
        return Ok((plugin, true));
    }
    let path = cached_plugin_directory(
        root,
        &install.install_path,
        name,
        market,
        registration,
        rules,
    )?;
    let load_path = match command::resolve_linked_root(&path, cwd, rules)? {
        Some(linked) => linked,
        None => path,
    };
    let entry = local
        .as_ref()
        .map(|local| &local.entry)
        .or_else(|| cached_marketplace_entry(documents, root, market, registration, name, rules));
    let plugin = LocalPlugin::load_marketplace(&load_path, name, entry, rules, hooks_only)
        .map_err(|error| error.to_string())?
        .with_skill_marketplace(market, &registration["source"], source);
    Ok((plugin, false))
}

pub(super) fn valid_seed_version(version: &str) -> bool {
    !version.is_empty()
        && version != "."
        && version != ".."
        && !version.contains(['/', '\\'])
        && !version.chars().any(char::is_control)
}

pub(super) fn seed_cached_plugin(
    seed_dir: &Path,
    market: &str,
    name: &str,
    registration: &Value,
    policy: &crate::settings::managed::PluginPolicy,
    rules: &PermissionRules,
    hooks_only: bool,
) -> Result<Option<(LocalPlugin, Option<String>)>, String> {
    if !component(market) || !component(name) {
        return Ok(None);
    }
    let id = format!("{name}@{market}");
    let plugin_cache = seed_dir.join("cache").join(market).join(name);
    let mut candidate_versions = Vec::new();
    if let Ok(Some(registry)) = read_registry(seed_dir, "installed_plugins.json", rules)
        && let Some(records) = registry["plugins"].get(&id).and_then(Value::as_array)
    {
        for record in records {
            if let Some(version) = record["version"].as_str().filter(|v| valid_seed_version(v)) {
                let path = plugin_cache.join(version);
                if path.is_dir() {
                    candidate_versions.push((version.to_owned(), path));
                }
            }
        }
    }
    if candidate_versions.is_empty()
        && let Ok(entries) = std::fs::read_dir(&plugin_cache)
    {
        let mut versions: Vec<_> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| {
                let version = entry.file_name().into_string().ok()?;
                valid_seed_version(&version).then_some((version, entry.path()))
            })
            .collect();
        versions.sort_by(|left, right| right.0.cmp(&left.0));
        candidate_versions = versions;
    }
    let Some((version, path)) = candidate_versions.into_iter().next() else {
        return Ok(None);
    };
    let manifest = manage::marketplace_document(seed_dir, registration, rules)
        .ok()
        .flatten();
    let entry = manifest
        .as_ref()
        .and_then(|document| marketplace_entry(&document.manifest, name).ok());
    if entry.is_some_and(command::is_command_source_entry)
        && policy.command_plugin_sources_disabled()
    {
        return Err(command::DISABLED_LOAD_ERROR.into());
    }
    let plugin = LocalPlugin::load_marketplace(&path, name, entry, rules, hooks_only)
        .map(|plugin| plugin.with_skill_marketplace(market, &registration["source"], None))
        .map_err(|error| error.to_string())?;
    Ok(Some((plugin, Some(version))))
}

pub(super) fn cached_marketplace_entry<'a>(
    documents: &'a mut BTreeMap<String, Option<manage::MarketplaceDocument>>,
    root: &Path,
    market: &str,
    registration: &Value,
    name: &str,
    rules: &PermissionRules,
) -> Option<&'a Value> {
    let document = documents.entry(market.to_owned()).or_insert_with(|| {
        manage::marketplace_document(root, registration, rules)
            .ok()
            .flatten()
    });
    marketplace_entry(&document.as_ref()?.manifest, name).ok()
}

pub(super) fn cached_plugin_directory(
    root: &Path,
    install_path: &Path,
    name: &str,
    market: &str,
    registration: &Value,
    rules: &PermissionRules,
) -> Result<PathBuf, String> {
    let cached_versions = root
        .join("cache")
        .join(manage::cache_market(market, registration))
        .join(name);
    if !install_path.is_absolute() || !rules.permits_context_file(install_path) {
        return Err("Cannot read the recorded plugin directory".into());
    }
    let path = install_path
        .canonicalize()
        .map_err(|error| format!("Cannot open the recorded plugin directory: {error}"))?;
    if path == cached_versions || !path.starts_with(&cached_versions) {
        return Err("Recorded install path is outside this plugin's cache".into());
    }
    if !path.is_dir() || !rules.permits_context_file(&path) {
        return Err("Cannot read the recorded plugin directory".into());
    }
    Ok(path)
}
