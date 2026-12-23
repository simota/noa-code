use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    Failure, MARKETPLACES, MarketplaceCommand, Store, SyncMode, WriteScope, component, git,
    git_marketplace_document, hosted, local_marketplace, marketplace_name, refresh, report, tui,
    update_settings_file, utf8_path,
};

pub(super) enum MarketplaceLocation {
    Local(PathBuf),
    Git(git::Checkout),
    Hosted(hosted::Download),
}

pub(super) struct AddedMarketplace {
    pub(super) name: String,
    pub(super) existing: bool,
}

impl AddedMarketplace {
    pub(super) fn message(&self, scope: WriteScope) -> String {
        let scope = scope.record_scope().label();
        if self.existing {
            format!(
                "Marketplace '{}' already on disk — declared in {scope} settings",
                self.name
            )
        } else {
            format!(
                "Successfully added marketplace: {} (declared in {scope} settings)",
                self.name
            )
        }
    }
}

impl MarketplaceLocation {
    pub(super) fn publish(&self, root: &Path, name: &str) -> io::Result<PathBuf> {
        match self {
            Self::Local(path) => Ok(path.clone()),
            Self::Git(checkout) => checkout.publish(root, name),
            Self::Hosted(download) => download.publish(root, name),
        }
    }
}

impl<'a> Store<'a> {
    pub(in crate::plugins) async fn marketplace(
        self,
        command: MarketplaceCommand,
    ) -> Result<(), String> {
        match command {
            MarketplaceCommand::Add {
                source,
                scope,
                sparse,
                json,
            } => {
                let result = match self.marketplace_source(&source) {
                    Ok(mut source) => {
                        if !sparse.is_empty() {
                            let kind = source["source"].as_str().expect("resolved source");
                            if !matches!(kind, "github" | "git") {
                                return Err(format!(
                                    "--sparse works only with github and git marketplace sources (got: {kind})"
                                ));
                            }
                            source["sparsePaths"] = serde_json::json!(sparse);
                        }
                        self.add_marketplace(&source, Some(scope)).await
                    }
                    Err(error) => Err(error),
                };
                let message = result
                    .as_ref()
                    .map(|market| market.message(scope))
                    .map_err(|error| error.message.clone());
                let details = match result {
                    Ok(market) => json!({"marketplace":market.name}),
                    Err(error) => json!({"failureCode":error.code}),
                };
                report("marketplace-add", json, &message, details)
            }
            MarketplaceCommand::Update { name, json } => {
                let result = self.update_marketplaces(name.as_deref(), json).await;
                report(
                    "marketplace-update",
                    json,
                    &result,
                    json!({"marketplace":name}),
                )
            }
            MarketplaceCommand::Remove { name, scope, json } => {
                self.remove_marketplace(&name, scope, json)
            }
            MarketplaceCommand::List { json: as_json } => self.list_marketplaces(as_json),
        }
    }

    fn list_marketplaces(self, as_json: bool) -> Result<(), String> {
        let markets = self.catalog()?;
        if as_json {
            let rows: Vec<_> = markets
                .iter()
                .map(|(name, entry)| {
                    let mut row = json!({
                    "name": name, "source": entry["source"]["source"],
                    "installLocation": entry["installLocation"],
                    });
                    if let Some(path) = entry["source"]["path"].as_str() {
                        row["path"] = json!(path);
                    }
                    if entry["source"]["source"] == "url"
                        && let Some(url) = entry["source"]["url"].as_str()
                        && let Ok(public) = hosted::parse(url)
                    {
                        row["url"] = public["url"].clone();
                    }
                    for field in ["repo", "ref"] {
                        if let Some(value) = entry["source"][field].as_str() {
                            row[field] = json!(value);
                        }
                    }
                    if let Some(enabled) = entry["autoUpdate"].as_bool() {
                        row["autoUpdate"] = json!(enabled);
                    }
                    row
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&rows).map_err(|error| error.to_string())?
            );
        } else if markets.is_empty() {
            println!("No marketplaces configured.");
        } else {
            println!("Configured marketplaces:");
            for (name, entry) in markets {
                let source = entry["source"]["source"].as_str().unwrap_or("unknown");
                println!(
                    "  {}\n    Source: {}",
                    tui::safe_text(&name),
                    tui::safe_text(source)
                );
            }
        }
        Ok(())
    }

    pub(super) fn marketplace_source(self, source: &Path) -> Result<Value, Failure> {
        let requested = if let Ok(relative) = source.strip_prefix("~") {
            std::env::home_dir()
                .ok_or("Cannot locate the home directory")?
                .join(relative)
        } else {
            self.cwd.join(source)
        };
        if !self.rules.permits_context_file(&requested) {
            return Err("Cannot access marketplace source".into());
        }
        if !requested.exists() {
            let input = utf8_path(source)?;
            if let Some(parsed) =
                git::parse(input).map_err(|error| Failure::new(error, "invalid_source"))?
            {
                return Ok(parsed);
            }
            let message = if source.is_absolute()
                || ["./", "../", "~/"]
                    .iter()
                    .any(|prefix| input.starts_with(prefix))
            {
                let path: PathBuf = requested.components().collect();
                format!("Path does not exist: {}", path.display())
            } else {
                "Invalid marketplace source format. Try: owner/repo, https://..., or ./path".into()
            };
            return Err(Failure::new(message, "invalid_source"));
        }
        let source = requested
            .canonicalize()
            .map_err(|error| format!("Cannot open a local marketplace source: {error}"))?;
        let path = utf8_path(&source)?;
        let kind = if source.is_dir() { "directory" } else { "file" };
        Ok(json!({"source":kind,"path":path}))
    }

    pub(super) async fn add_marketplace(
        self,
        source: &Value,
        declaration: Option<WriteScope>,
    ) -> Result<AddedMarketplace, Failure> {
        self.check_marketplace_source(source)?;
        let markets = self.catalog()?;
        if let Some((name, registration)) = markets.iter().find(|(_, entry)| {
            let known = &entry["source"];
            known == source || (declaration.is_none() && git::same_source(known, source))
        }) {
            self.check_registered_marketplace(name, Some(registration))?;
            if let Some(scope) = declaration {
                self.check_marketplace_is_writable(name)?;
                self.declare_marketplace(name, source, scope)?;
            }
            return Ok(AddedMarketplace {
                name: name.clone(),
                existing: true,
            });
        }
        let root = self.registry_root()?;
        self.check_marketplace_registry(&root)?;
        let (location, document) = match source["source"].as_str() {
            Some("directory" | "file") => {
                let path = Path::new(source["path"].as_str().expect("resolved local path"));
                let (market_root, document) = local_marketplace(path, self.rules)
                    .map_err(|error| Failure::new(error, "manifest_missing"))?;
                (MarketplaceLocation::Local(market_root), document)
            }
            _ => self.fetch_marketplace(&root, None, source).await?,
        };
        let name = marketplace_name(&document)?;
        self.check_marketplace_is_writable(name)?;
        if markets.contains_key(name) {
            let (message, code) = if declaration.is_some() {
                (
                    format!(
                        "Cannot add marketplace {name:?}: its source differs from the registered source"
                    ),
                    "declared",
                )
            } else {
                (
                    format!(
                        "Marketplace {name:?} is already added from a different source. To use this source instead, remove that marketplace first with noa-code plugin marketplace remove {name}."
                    ),
                    "name_taken",
                )
            };
            return Err(Failure::new(message, code));
        }
        self.register_marketplace(
            name,
            source,
            location,
            declaration.unwrap_or(WriteScope::User),
        )?;
        Ok(AddedMarketplace {
            name: name.to_owned(),
            existing: false,
        })
    }

    pub(super) fn check_marketplace_is_writable(self, name: &str) -> Result<(), Failure> {
        if self
            .marketplace_policy()?
            .declared_marketplaces()
            .contains_key(name)
        {
            return Err(Failure::new(
                format!("Marketplace {name:?} is declared by managed settings"),
                "managed_policy",
            ));
        }
        if let Ok(markets) = self.catalog()
            && let Some(seed) = markets
                .get(name)
                .and_then(|record| record[crate::plugins::SEED_DIR_FIELD].as_str())
        {
            return Err(Failure::new(
                format!("Marketplace '{name}' is provided by read-only seed directory {seed}"),
                "seed_readonly",
            ));
        }
        Ok(())
    }

    pub(super) async fn fetch_marketplace(
        self,
        root: &Path,
        name: Option<&str>,
        source: &Value,
    ) -> Result<(MarketplaceLocation, Value), String> {
        if source["source"] == "url" {
            let blocked = self
                .marketplace_policy()?
                .marketplace_headers_helper_blocked(name);
            let helper = hosted::HelperContext {
                marketplace: name,
                config_dir: self.config,
                blocked,
            };
            let (download, document) = hosted::Download::fetch(source, helper).await?;
            return Ok((MarketplaceLocation::Hosted(download), document));
        }
        let checkout = git::Checkout::fetch(root, source).await?;
        let (_, document) = git_marketplace_document(&checkout.path, source, self.rules)?;
        Ok((MarketplaceLocation::Git(checkout), document))
    }

    pub(super) fn check_marketplace_registry(self, root: &Path) -> Result<(), String> {
        if !self.rules.permits_context_file(&root.join(MARKETPLACES)) {
            return Err("Cannot access the marketplace registry".into());
        }
        Ok(())
    }

    pub(super) fn register_marketplace(
        self,
        name: &str,
        source: &Value,
        location: MarketplaceLocation,
        scope: WriteScope,
    ) -> Result<(), String> {
        let root = self.registry_root()?;
        self.check_marketplace_registry(&root)?;
        let record = update_settings_file(&root, MARKETPLACES, |markets| {
            if markets.contains_key(name) {
                return Err(io::Error::other("Marketplace registration changed during add"));
            }
            let path = location.publish(&root, name)?;
            let mut record = json!({"source":source,"installLocation":utf8_path(&path).map_err(io::Error::other)?});
            refresh::mark_refreshed(&mut record);
            markets.insert(name.to_owned(), record.clone());
            Ok(record)
        })
        .map_err(|error| format!("Cannot register marketplace: {error}"))?;
        if let Err(mut error) = self.declare_marketplace(name, source, scope) {
            if let Err(restore) = update_settings_file(&root, MARKETPLACES, |markets| {
                if markets.get(name) != Some(&record) {
                    return Err(io::Error::other(
                        "Marketplace registration changed during add",
                    ));
                }
                markets.remove(name);
                Ok(())
            }) {
                error.push_str(&format!(". Cannot restore marketplace registry: {restore}"));
            }
            return Err(error);
        }
        Ok(())
    }

    fn declare_marketplace(
        self,
        name: &str,
        source: &Value,
        scope: WriteScope,
    ) -> Result<(), String> {
        self.change_setting(scope, "extraKnownMarketplaces", |declared| {
            let entry = declared
                .entry(name)
                .or_insert_with(|| json!({"source":source}));
            if entry["source"] != *source {
                return Err(io::Error::other(
                    "Marketplace source differs from the settings declaration",
                ));
            }
            Ok(())
        })
    }

    async fn update_marketplaces(
        self,
        name: Option<&str>,
        as_json: bool,
    ) -> Result<String, String> {
        if as_json && name.is_none() {
            return Err("--json requires a marketplace name for update".into());
        }
        let markets = self.catalog()?;
        if let Some(name) = name {
            let policy = self.marketplace_policy()?;
            if let Some(declaration) = policy.declared_marketplaces().get(name) {
                self.sync_declared_marketplace(name, declaration, SyncMode::Refresh)
                    .await?;
                return Ok(format!("Successfully updated marketplace: {name}"));
            }
            let record = markets
                .get(name)
                .ok_or_else(|| format!("Marketplace {name} not found"))?;
            self.update_marketplace(name, record).await?;
            return Ok(format!("Successfully updated marketplace: {name}"));
        }
        let mut changed = 0;
        let mut failures = Vec::new();
        for (name, record) in markets {
            match self.update_marketplace(&name, &record).await {
                Ok(()) => changed += 1,
                Err(error) => failures.push(format!("{name}: {error}")),
            }
        }
        if failures.is_empty() {
            Ok(format!("Successfully updated {changed} marketplaces"))
        } else {
            Err(format!(
                "Updated {changed} marketplaces. {}",
                failures.join(" · ")
            ))
        }
    }

    pub(super) async fn update_marketplace(
        self,
        name: &str,
        registration: &Value,
    ) -> Result<(), String> {
        if !component(name) {
            return Err("Invalid marketplace name".into());
        }
        if let Some(seed) = registration[crate::plugins::SEED_DIR_FIELD].as_str() {
            return Err(format!(
                "Marketplace '{name}' is provided by read-only seed directory {seed} and cannot be updated"
            ));
        }
        let policy = self.marketplace_policy()?;
        if let Some(declaration) = policy.declared_marketplaces().get(name) {
            return self
                .sync_declared_marketplace(name, declaration, SyncMode::Refresh)
                .await
                .map(|_| ());
        }
        self.check_registered_marketplace(name, Some(registration))
            .map_err(|error| error.message)?;
        let source = &registration["source"];
        if matches!(source["source"].as_str(), Some("file" | "directory")) {
            let path = source["path"]
                .as_str()
                .map(Path::new)
                .ok_or("Missing local marketplace path")?;
            let (_, document) = local_marketplace(path, self.rules)?;
            if marketplace_name(&document)? != name {
                return Err("Marketplace name changed in the manifest".into());
            }
            return Ok(());
        }
        let root = self.registry_root()?;
        self.check_marketplace_registry(&root)?;
        let (location, document) = self.fetch_marketplace(&root, Some(name), source).await?;
        if marketplace_name(&document)? != name {
            return Err("Marketplace name changed in the manifest".into());
        }
        update_settings_file(&root, MARKETPLACES, |markets| {
            let current = markets
                .get_mut(name)
                .filter(|current| *current == registration)
                .ok_or_else(|| {
                    io::Error::other("Marketplace registration changed during update")
                })?;
            let path = location.publish(&root, name)?;
            current["installLocation"] = json!(utf8_path(&path).map_err(io::Error::other)?);
            refresh::mark_refreshed(current);
            Ok(())
        })
        .map_err(|error| format!("Cannot update marketplace: {error}"))
    }
}
