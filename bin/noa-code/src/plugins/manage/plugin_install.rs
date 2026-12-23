use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::{
    Failure, MarketplaceDocument, Store, WriteScope, automatic, cache_market, command, component,
    install, marketplace_document, marketplace_entry, plugin_id, relative_plugin_directory, report,
    tui,
};
use crate::plugins::ManagedPluginReport;
use crate::settings::{Settings, managed};

pub(super) struct InstallSource {
    pub(super) cache_market: String,
    pub(super) location: InstallLocation,
    pub(super) entry: Value,
    pub(super) dependencies: DependencyMetadata,
}

#[derive(Clone, Default)]
pub(super) struct DependencyMetadata {
    pub(super) entry: Option<Value>,
    pub(super) allowed_markets: Vec<String>,
}

impl DependencyMetadata {
    pub(super) fn from_marketplace(document: &Value, entry: Option<&Value>) -> Self {
        Self {
            entry: entry.and_then(|entry| entry.get("dependencies")).cloned(),
            allowed_markets: document["allowCrossMarketplaceDependenciesOn"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        }
    }
}

pub(super) enum InstallLocation {
    Local {
        path: PathBuf,
        checkout: Option<PathBuf>,
    },
    Remote(Value),
    Command(command::CommandSourceSpec),
}

impl<'a> Store<'a> {
    pub(in crate::plugins) async fn install(
        self,
        plugin: &str,
        marketplace: Option<&Path>,
        scope: WriteScope,
        as_json: bool,
        settings: &Settings,
    ) -> Result<(), String> {
        let label = scope.record_scope().label();
        let plugin = if let Some(marketplace) = marketplace {
            if plugin.contains('@') {
                return Err(
                    "Name the marketplace once: <plugin>@<marketplace>, or noa-code plugin install <plugin> --marketplace <source>".into(),
                );
            }
            if !component(plugin) {
                return Err("--marketplace needs the plugin's bare name".into());
            }
            let result = match self.marketplace_source(marketplace) {
                Ok(source) => self.add_marketplace(&source, None).await,
                Err(error) => Err(error),
            };
            let market = match result {
                Ok(market) => market,
                Err(error) => {
                    return report(
                        "install",
                        as_json,
                        &Err(error.message),
                        json!({"plugin":plugin,"scope":label,"failureCode":error.code}),
                    );
                }
            };
            if !as_json {
                let message = if market.existing {
                    format!("Marketplace '{}' is already added", market.name)
                } else {
                    market.message(WriteScope::User)
                };
                println!("{}", tui::safe_text(&message));
            }
            Cow::Owned(format!("{plugin}@{}", market.name))
        } else {
            Cow::Borrowed(plugin)
        };
        let (result, warning) = match self
            .refresh_qualified_install(&plugin, settings, false)
            .await
        {
            Ok(warning) => (self.install_plugin(&plugin, scope).await, warning),
            Err(error) => (Err(error), None),
        };
        Self::report_install(&plugin, scope, as_json, result, warning)
    }

    pub(super) fn report_install(
        plugin: &str,
        scope: WriteScope,
        as_json: bool,
        result: Result<install::Installed, Failure>,
        warning: Option<String>,
    ) -> Result<(), String> {
        if !as_json && let Some(warning) = &warning {
            eprintln!("{}", tui::safe_text(warning));
        }
        let label = scope.record_scope().label();
        let with_warning = |message: String| match &warning {
            Some(warning) if as_json => format!("{message}\n{warning}"),
            _ => message,
        };
        let message = result
            .as_ref()
            .map(|result| with_warning(result.message(label)))
            .map_err(|error| with_warning(error.message.clone()));
        let mut details = json!({"plugin":plugin,"scope":label});
        match &result {
            Ok(result) => details["pluginId"] = json!(result.id),
            Err(error) => details["failureCode"] = json!(error.code),
        }
        report("install", as_json, &message, details)
    }

    pub(super) async fn install_plugin(
        self,
        plugin: &str,
        scope: WriteScope,
    ) -> Result<install::Installed, Failure> {
        let markets = self.catalog()?;
        let (id, source) = if let Some((name, market)) = plugin_id(plugin) {
            self.check_plugin_installable(plugin)?;
            let Some(registration) = markets.get(market) else {
                self.check_registered_marketplace(market, None)?;
                return Err(format!("Marketplace {market} not found").into());
            };
            let source = self
                .install_source(registration, name, market)?
                .ok_or("Unsupported plugin source in the registered marketplace")?;
            (plugin.to_owned(), source)
        } else if component(plugin) {
            let mut matches = Vec::new();
            let mut restricted = None;
            for (market, record) in &markets {
                match self.install_source(record, plugin, market) {
                    Ok(Some(source)) => matches.push((format!("{plugin}@{market}"), source)),
                    Err(error) if error.code == Some("managed_policy") => {
                        restricted.get_or_insert(error);
                    }
                    _ => {}
                }
            }
            match matches.len() {
                1 => matches.pop().expect("matched plugin"),
                0 => {
                    return Err(restricted.unwrap_or_else(|| {
                        format!("Plugin {plugin} not found in a registered marketplace").into()
                    }));
                }
                _ => {
                    return Err(
                        "Plugin is in more than one marketplace. Specify name@marketplace.".into(),
                    );
                }
            }
        } else {
            return Err("Expected a plugin name or name@marketplace".into());
        };
        install::install(self, markets, id, source, scope).await
    }

    pub(in crate::plugins) async fn provision_managed_plugins(
        self,
        network_disabled: bool,
    ) -> Result<ManagedPluginReport, String> {
        if !self
            .raw_marketplace_policy()?
            .plugin_states()
            .any(|(id, enabled)| enabled && plugin_id(id).is_some())
        {
            return Ok(ManagedPluginReport::default());
        }
        let _mutation = self.lock_mutations()?;
        let policy = self.marketplace_policy()?;
        let store = self.with_managed(&policy);
        let required: Vec<_> = policy
            .plugin_states()
            .filter_map(|(id, enabled)| {
                let (name, market) = plugin_id(id)?;
                enabled.then_some((id, name, market))
            })
            .collect();
        let mut report = ManagedPluginReport::default();
        if required.is_empty() {
            return Ok(report);
        }
        let markets = store.catalog()?;
        for (id, _, _) in required {
            let result = store
                .provision_managed_plugin(&markets, &policy, id, network_disabled)
                .await;
            match result {
                Ok((changed, resolution)) => {
                    report.changed |= changed;
                    report.errors.extend(
                        resolution
                            .into_parts()
                            .1
                            .into_iter()
                            .map(|warning| format!("{id}: {warning}")),
                    );
                }
                Err(error) => report.errors.push(format!("{id}: {error}")),
            }
        }
        Ok(report)
    }

    pub(super) async fn provision_managed_plugin(
        self,
        markets: &Map<String, Value>,
        policy: &managed::PluginPolicy,
        id: &str,
        network_disabled: bool,
    ) -> Result<(bool, install::Resolution), String> {
        let (name, market) = plugin_id(id).ok_or("Invalid managed plugin ID")?;
        let registration = markets.get(market);
        self.check_registered_marketplace(market, registration)
            .map_err(|error| error.message)?;
        let registration =
            registration.ok_or_else(|| format!("Marketplace {market:?} is not registered"))?;
        let source = if policy
            .renamed_plugins()
            .values()
            .any(|target| target.as_deref() == Some(id))
        {
            let document = marketplace_document(&self.registry_root()?, registration, self.rules)?
                .ok_or("Replacement marketplace contents are unavailable")?;
            let entry = marketplace_entry(&document.manifest, name)?;
            if automatic::needs_individual_update(entry) {
                return Err("Replacement plugin requires an individual update".into());
            }
            self.install_source_from_entry(registration, market, &document, entry)
        } else {
            self.install_source(registration, name, market)
        }
        .map_err(|error| error.message)?
        .ok_or("Unsupported plugin source in the registered marketplace")?;
        install::provision_managed(self, markets, id, source, network_disabled).await
    }

    pub(super) fn install_source(
        self,
        registration: &Value,
        name: &str,
        market: &str,
    ) -> Result<Option<InstallSource>, Failure> {
        self.check_plugin_installable(&format!("{name}@{market}"))?;
        self.check_registered_marketplace(market, Some(registration))?;
        let Some(document) =
            marketplace_document(&self.registry_root()?, registration, self.rules)?
        else {
            return Ok(None);
        };
        let entry = marketplace_entry(&document.manifest, name).map_err(|_| {
            let market = document.manifest["name"].as_str().unwrap_or_default();
            Failure::new(
                format!("Plugin {name:?} not found in marketplace {market:?}. Your local copy may be out of date — try `noa-code plugin marketplace update {market}`."),
                "not_found",
            )
        })?;
        self.install_source_from_entry(registration, market, &document, entry)
    }

    pub(super) fn install_source_from_entry(
        self,
        registration: &Value,
        market: &str,
        document: &MarketplaceDocument,
        entry: &Value,
    ) -> Result<Option<InstallSource>, Failure> {
        let source = &entry["source"];
        let location = if matches!(
            source["source"].as_str(),
            Some("github" | "url" | "git-subdir")
        ) {
            InstallLocation::Remote(source.clone())
        } else if source["source"].as_str() == Some("command") {
            if self.marketplace_policy()?.command_plugin_sources_disabled() {
                return Err(Failure::new(command::DISABLED_ERROR, "managed_policy"));
            }
            let spec = command::CommandSourceSpec::parse(source)?;
            InstallLocation::Command(spec)
        } else if source.is_string() {
            let root = document
                .root
                .as_deref()
                .ok_or("Hosted marketplaces cannot install relative-path plugin sources")?;
            let path = relative_plugin_directory(root, &document.manifest, entry, self.rules)?
                .expect("relative source");
            InstallLocation::Local {
                path,
                checkout: document.checkout.clone(),
            }
        } else {
            return Ok(None);
        };
        Ok(Some(InstallSource {
            cache_market: cache_market(market, registration).to_owned(),
            location,
            entry: entry.clone(),
            dependencies: DependencyMetadata::from_marketplace(&document.manifest, Some(entry)),
        }))
    }
}
