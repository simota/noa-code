use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::{fs, io};

use noa_code_tools::{LocalPlugin, PermissionRules};
use reqwest::Url;
use serde_json::{Value, json};

use super::super::Entry;
use super::super::marketplace_plugin_path;
use super::{Scope, Store, WriteScope, marketplace_document, plugin_id, relative_plugin_directory};

impl Store<'_> {
    pub(in crate::plugins) fn list_json(
        self,
        entries: &[Entry],
        available: bool,
        data_size: Option<Option<&str>>,
    ) -> Result<Value, String> {
        if let Some(Some(id)) = data_size
            && !entries
                .iter()
                .any(|entry| entry.id == id && entry.install.scope != Scope::Session)
        {
            return Err("--data-size names a plugin that is not installed".into());
        }

        let project = self
            .sources
            .project
            .then(|| self.read_scope(WriteScope::Project).ok())
            .flatten();
        let data_root = data_size.map(|_| {
            self.registry_root()?
                .canonicalize()
                .map(|root| root.join("data"))
                .map_err(|error| error.to_string())
        });
        let mut sizes = BTreeMap::new();
        let rows: Vec<_> = entries
            .iter()
            .map(|entry| {
                let mut row = entry.json();
                if entry.install.scope == Scope::Session {
                    return row;
                }
                let shared = project
                    .as_ref()
                    .is_some_and(|settings| settings["enabledPlugins"][&entry.id] == true);
                row["projectEnabled"] = json!(shared);
                if let (Some(target), Some(root), Some((name, market))) =
                    (data_size, &data_root, plugin_id(&entry.id))
                    && target.is_none_or(|id| entry.id == id)
                {
                    match sizes.entry(entry.id.as_str()).or_insert_with(|| {
                        root.as_ref().ok().and_then(|root| {
                            let path = root.join(format!("{name}-{market}"));
                            data_bytes(root, &path, self.rules).ok()
                        })
                    }) {
                        Some(0) => {}
                        Some(bytes) => {
                            row["dataDirSize"] = json!({"bytes":bytes,"human":human_bytes(*bytes)});
                        }
                        None => row["dataDirUnreadable"] = json!(true),
                    }
                }
                row
            })
            .collect();
        if available {
            let mut offers = self.list_offers(entries, None)?;
            for offer in &mut offers {
                if let Some(object) = offer.as_object_mut() {
                    object.remove("noaRelevance");
                }
            }
            Ok(json!({"installed": rows, "available": offers}))
        } else {
            Ok(Value::Array(rows))
        }
    }

    pub(super) fn list_offers(
        self,
        entries: &[Entry],
        marketplace: Option<&str>,
    ) -> Result<Vec<Value>, String> {
        let root = self.registry_root()?;
        let policy = self.marketplace_policy()?;
        let mut seen: BTreeSet<_> = entries
            .iter()
            .filter(|entry| entry.install.applies(self.cwd, self.sources))
            .map(|entry| entry.id.clone())
            .collect();
        let mut offers = Vec::new();
        let markets = self.catalog()?;
        if let Some(name) = marketplace
            && !markets.contains_key(name)
        {
            return Err(format!("Marketplace {name:?} is no longer registered"));
        }
        for (market, registration) in markets {
            if marketplace.is_some_and(|name| name != market) {
                continue;
            }
            if let Err(error) = policy.check_marketplace(&market, Some(&registration)) {
                if marketplace.is_some() {
                    return Err(error);
                }
                continue;
            }
            let document = match marketplace_document(&root, &registration, self.rules) {
                Ok(Some(document)) => document,
                Ok(None) => continue,
                Err(error) if marketplace.is_some() => return Err(error),
                Err(error) => {
                    eprintln!(
                        "Cannot list marketplace {}: {}",
                        super::tui::safe_text(&market),
                        super::tui::safe_text(&error)
                    );
                    continue;
                }
            };
            for entry in document.manifest["plugins"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let Some(name) = entry["name"].as_str() else {
                    continue;
                };
                let id = format!("{name}@{market}");
                let Some(source) = display_source(
                    &entry["source"],
                    document.manifest["metadata"]["pluginRoot"].as_str(),
                ) else {
                    continue;
                };
                if plugin_id(&id) != Some((name, market.as_str()))
                    || policy.plugin_state(&id) == Some(false)
                    || !seen.insert(id.clone())
                {
                    continue;
                }
                let description = entry["description"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| {
                        let path = relative_plugin_directory(
                            document.root.as_deref()?,
                            &document.manifest,
                            entry,
                            self.rules,
                        )
                        .ok()??;
                        LocalPlugin::manifest_description(&path, name, self.rules)
                            .ok()
                            .flatten()
                    });
                let mut offer =
                    json!({"pluginId":id,"name":name,"marketplaceName":market,"source":source});
                if let Some(description) = description {
                    offer["description"] = json!(description);
                }
                if let Some(version) = entry["version"].as_str() {
                    offer["version"] = json!(version);
                }
                if policy.allows_plugin_suggestions(&market, &registration)
                    && let Some(relevance) = entry.get("relevance").filter(|v| v.is_object())
                {
                    offer["noaRelevance"] = relevance.clone();
                }
                offers.push(offer);
            }
        }
        Ok(offers)
    }
}

fn display_source(source: &Value, plugin_root: Option<&str>) -> Option<Value> {
    if let Some(source) = source.as_str() {
        return Some(match marketplace_plugin_path(source, plugin_root) {
            Ok(path) => json!(path),
            Err(error) => json!({"source":"unsupported","error":error}),
        });
    }
    let mut display = json!({"source":source["source"].as_str()?});
    for key in [
        "repo", "url", "path", "ref", "sha", "package", "registry", "version", "command", "mode",
    ] {
        let value = source[key].as_str().and_then(|value| {
            if matches!(key, "url" | "registry") {
                public_source_url(value)
            } else {
                Some(value.to_owned())
            }
        });
        if let Some(value) = value {
            display[key] = json!(value);
        }
    }
    if source["source"] == "command"
        && let Some(timeout) = source["timeout"].as_u64()
    {
        display["timeout"] = json!(timeout);
    }
    Some(display)
}

fn public_source_url(value: &str) -> Option<String> {
    let Ok(mut url) = Url::parse(value) else {
        return (!value.contains("://"))
            .then(|| value.split(['?', '#']).next().unwrap_or(value).to_owned());
    };
    if url.query().is_none()
        && url.fragment().is_none()
        && url.password().is_none()
        && (!matches!(url.scheme(), "http" | "https") || url.username().is_empty())
    {
        return Some(value.into());
    }
    let _ = url.set_password(None);
    if matches!(url.scheme(), "http" | "https") {
        let _ = url.set_username("");
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

fn data_bytes(data: &Path, directory: &Path, rules: &PermissionRules) -> io::Result<u64> {
    let check_dir = |path: &Path| {
        if !rules.permits_context_file(path) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        match path.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() && path.canonicalize()? == path => Ok(true),
            Ok(_) => Err(io::Error::from(io::ErrorKind::NotADirectory)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    };
    if !check_dir(data)? {
        return Ok(0);
    }
    let mut pending = vec![directory.to_owned()];
    let mut bytes = 0_u64;
    while let Some(path) = pending.pop() {
        if !check_dir(&path)? {
            continue;
        }
        for entry in fs::read_dir(&path)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                if !rules.permits_context_file(&path) {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
                let metadata = entry.metadata()?;
                if metadata.is_file() {
                    bytes = bytes.saturating_add(metadata.len());
                }
            }
        }
    }
    Ok(bytes)
}

fn human_bytes(bytes: u64) -> String {
    let Some((unit, divisor)) = [("GB", 1_u64 << 30), ("MB", 1 << 20), ("KB", 1 << 10)]
        .into_iter()
        .find(|(_, divisor)| bytes >= *divisor)
    else {
        return format!("{bytes} bytes");
    };
    let number = format!("{:.1}", bytes as f64 / divisor as f64);
    format!("{}{unit}", number.strip_suffix(".0").unwrap_or(&number))
}
