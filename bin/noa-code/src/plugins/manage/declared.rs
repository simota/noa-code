use std::io;
use std::path::Path;

use noa_code_tools::PermissionRules;
use serde_json::{Map, Value, json};

use super::{
    MARKETPLACES, MarketplaceLocation, Store, git, hosted, local_marketplace, marketplace_document,
    marketplace_name, plugin_id, read_registry, update_settings_file, utf8_path,
};
use crate::plugins::ManagedPluginReport;
use crate::settings::managed::{MarketplaceDeclaration, PluginPolicy};

const MANAGED_MARKETPLACES: &str = "noa_managed_marketplaces.json";
const CACHE_PREFIX: &str = ".managed-";

pub(super) enum SyncMode {
    Reconcile { network_disabled: bool },
    Refresh,
}

fn read_markets(
    root: &Path,
    file: &str,
    rules: &PermissionRules,
) -> Result<Map<String, Value>, String> {
    match read_registry(root, file, rules)? {
        Some(Value::Object(markets)) => Ok(markets),
        None => Ok(Map::new()),
        _ => Err(format!("Expected an object in {file}")),
    }
}

pub(in crate::plugins) fn effective_marketplaces(
    root: &Path,
    rules: &PermissionRules,
    policy: &PluginPolicy,
) -> Result<Map<String, Value>, String> {
    let mut markets = read_markets(root, MARKETPLACES, rules)?;
    if !policy.declared_marketplaces().is_empty() {
        let mut managed = read_markets(root, MANAGED_MARKETPLACES, rules)?;
        for (name, declaration) in policy.declared_marketplaces() {
            markets.remove(name);
            if let Ok(source) = source_metadata(name, &declaration.source)
                && let Some(record) = managed.remove(name)
                && cache_namespace(&record).is_some()
                && record["source"] == source
            {
                markets.insert(name.clone(), with_declaration(record, name, declaration));
            }
        }
    }
    for seed in crate::plugins::seed_directories() {
        let Ok(canonical) = seed.canonicalize() else {
            continue;
        };
        if !canonical.is_dir() {
            continue;
        }
        let Ok(seed_markets) = read_markets(&canonical, MARKETPLACES, rules) else {
            continue;
        };
        let seed_label = canonical.to_string_lossy().into_owned();
        for (name, mut record) in seed_markets {
            if markets.contains_key(&name) {
                continue;
            }
            if let Some(object) = record.as_object_mut() {
                object.insert(
                    crate::plugins::SEED_DIR_FIELD.into(),
                    json!(seed_label.clone()),
                );
                object.insert("autoUpdate".into(), json!(false));
                let local_checkout = canonical.join("marketplaces").join(&name);
                if local_checkout.is_dir() {
                    object.insert(
                        "installLocation".into(),
                        json!(local_checkout.to_string_lossy().into_owned()),
                    );
                }
            }
            markets.insert(name, record);
        }
    }
    Ok(markets)
}

fn with_declaration(mut record: Value, name: &str, declaration: &MarketplaceDeclaration) -> Value {
    record["source"] = declaration.source.clone();
    record["managedName"] = json!(name);
    if let Some(enabled) = declaration.auto_update {
        record["autoUpdate"] = json!(enabled);
    }
    record
}

fn cache_namespace(record: &Value) -> Option<&str> {
    record["cacheNamespace"]
        .as_str()
        .filter(|key| key.strip_prefix(CACHE_PREFIX).is_some_and(super::component))
}

pub(in crate::plugins) fn cache_market<'a>(name: &'a str, record: &'a Value) -> &'a str {
    cache_namespace(record).unwrap_or(name)
}

fn source_metadata(name: &str, source: &Value) -> Result<Value, String> {
    if plugin_id(&format!("entry@{name}")).is_none() || name == "anthropic-plugin-directory" {
        return Err("Invalid or reserved marketplace name".into());
    }
    match source["source"].as_str() {
        Some(kind @ ("directory" | "file")) => {
            let path = source["path"]
                .as_str()
                .filter(|path| Path::new(path).is_absolute())
                .ok_or("Managed marketplace needs an absolute path")?;
            Ok(json!({"source":kind,"path":path}))
        }
        Some("url") => hosted::parse(source["url"].as_str().ok_or("Missing marketplace URL")?),
        Some(kind @ ("git" | "github")) => {
            git::source_url(source)?;
            let location = if kind == "git" { "url" } else { "repo" };
            let mut identity = json!({"source":kind,(location):source[location]});
            if let Some(marketplace) = source.get(git::DIRECT_MARKETPLACE) {
                if marketplace != name
                    || source.get("path").is_some()
                    || source.get("sparsePaths").is_some()
                {
                    return Err("Invalid direct Git marketplace declaration".into());
                }
                identity[git::DIRECT_MARKETPLACE] = marketplace.clone();
            }
            for field in ["ref", "path"] {
                if let Some(value) = source.get(field) {
                    let value = value
                        .as_str()
                        .ok_or_else(|| format!("Git marketplace {field} must be a string"))?;
                    identity[field] = json!(value);
                }
            }
            if let Some(paths) = source.get("sparsePaths") {
                let paths = paths
                    .as_array()
                    .filter(|values| values.iter().all(Value::is_string))
                    .ok_or("Git marketplace sparsePaths must be an array of strings")?;
                identity["sparsePaths"] = json!(paths);
            }
            Ok(identity)
        }
        _ => Err("Unsupported managed marketplace source".into()),
    }
}

impl Store<'_> {
    pub(in crate::plugins) async fn reconcile_marketplace_declarations(
        self,
        network_disabled: bool,
    ) -> Result<ManagedPluginReport, String> {
        let policy = self.marketplace_policy()?;
        let mut report = ManagedPluginReport::default();
        if policy.declared_marketplaces().is_empty() {
            return Ok(report);
        }
        let _mutation = self.lock_mutations()?;
        for (name, declaration) in policy.declared_marketplaces() {
            match self
                .sync_declared_marketplace(
                    name,
                    declaration,
                    SyncMode::Reconcile { network_disabled },
                )
                .await
            {
                Ok(changed) => report.changed |= changed,
                Err(error) => report.errors.push(format!("Marketplace {name:?}: {error}")),
            }
        }
        Ok(report)
    }

    pub(super) async fn sync_declared_marketplace(
        self,
        name: &str,
        declaration: &MarketplaceDeclaration,
        mode: SyncMode,
    ) -> Result<bool, String> {
        let source = &declaration.source;
        self.check_marketplace_source(source)
            .map_err(|error| error.message)?;
        let identity = source_metadata(name, source)?;
        let root = self.registry_root()?;
        let registry_path = root.join(MANAGED_MARKETPLACES);
        if !self.rules.permits_context_file(&registry_path) {
            return Err("Cannot access the managed marketplace registry".into());
        }
        let root = root
            .canonicalize()
            .map_err(|error| format!("Cannot open the plugin registry: {error}"))?;
        let records = read_markets(&root, MANAGED_MARKETPLACES, self.rules)?;
        let previous = records.get(name);
        let same = previous.filter(|record| record["source"] == identity);
        let local = matches!(identity["source"].as_str(), Some("directory" | "file"));
        if let SyncMode::Reconcile { network_disabled } = mode {
            if let Some(record) = same
                && cache_namespace(record).is_some()
                && let Ok(Some(document)) = marketplace_document(
                    &root,
                    &with_declaration(record.clone(), name, declaration),
                    self.rules,
                )
                && marketplace_name(&document.manifest) == Ok(name)
            {
                return Ok(false);
            }
            if network_disabled && !local {
                return Ok(false);
            }
        }
        let key = match same.and_then(cache_namespace) {
            Some(known) => known.to_owned(),
            None => format!(
                "{CACHE_PREFIX}{}",
                crate::managed_sessions::random_session_id().map_err(|error| error.to_string())?
            ),
        };
        let (location, document) = if local {
            let path = Path::new(identity["path"].as_str().expect("validated local path"));
            if (identity["source"] == "directory" && !path.is_dir())
                || (identity["source"] == "file" && !path.is_file())
            {
                return Err("Declared marketplace path does not match its source type".into());
            }
            let (location, document) = local_marketplace(path, self.rules)?;
            (MarketplaceLocation::Local(location), document)
        } else {
            self.fetch_marketplace(&root, Some(name), source).await?
        };
        if marketplace_name(&document)? != name {
            return Err(
                "Marketplace name in the manifest differs from its managed settings key".into(),
            );
        }
        update_settings_file(&root, MANAGED_MARKETPLACES, |records| {
            if records.get(name) != previous {
                return Err(io::Error::other(
                    "Managed marketplace registry changed during refresh",
                ));
            }
            let location = location.publish(&root, &key)?;
            let path = utf8_path(&location).map_err(io::Error::other)?;
            let mut registration =
                json!({"source":identity,"installLocation":path,"cacheNamespace":key});
            super::refresh::mark_refreshed(&mut registration);
            records.insert(name.to_owned(), registration);
            Ok(())
        })
        .map(|()| true)
        .map_err(|error| format!("Cannot save managed marketplace: {error}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_hosted_marketplace_keeps_authentication_out_of_the_registry() {
        let source = json!({"source":"url","url":"https://example.com/marketplace.json",
            "headers":{"Authorization":"fixture"},"headersHelper":"fixture-helper"});
        assert_eq!(
            source_metadata("example", &source).unwrap(),
            json!({
                "source":"url","url":"https://example.com/marketplace.json"
            })
        );
        let declaration = MarketplaceDeclaration {
            source: source.clone(),
            auto_update: Some(false),
        };
        let effective = with_declaration(
            json!({"source":source_metadata("example", &source).unwrap()}),
            "example",
            &declaration,
        );
        assert_eq!(effective["source"], source);
        assert_eq!(effective["autoUpdate"], false);
    }
}
