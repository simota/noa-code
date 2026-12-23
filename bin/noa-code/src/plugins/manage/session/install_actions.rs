use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::super::{
    MarketplaceLocation, Store, WriteScope, component, git, git_marketplace_document,
    marketplace_document, marketplace_name, tui,
};
use crate::settings::{Settings, managed::PluginPolicy};

impl<'a> Store<'a> {
    pub(crate) async fn install_in_session(
        self,
        id: &str,
        scope: WriteScope,
        policy: &'a PluginPolicy,
    ) -> Result<(), String> {
        let store = self.with_managed(policy);
        let _mutation = self.lock_mutations()?;
        let result = store.install_plugin(id, scope).await;
        Self::report_install(id, scope, false, result, None)
    }

    pub(crate) async fn install_direct_git(
        self,
        mut source: Value,
        settings: &'a Settings,
    ) -> Result<Option<String>, String> {
        let initial = &settings.managed_plugins;
        if !self.sources.user
            || settings.bare()
            || settings.safe_mode()
            || initial.sideload_flags_disabled()
        {
            return Err(
                "Direct Git plugin installation requires user plugins to be enabled.".into(),
            );
        }
        let store = self.with_managed(initial);
        store
            .check_marketplace_source(&source)
            .map_err(|error| error.message)?;
        let _mutation = store.lock_mutations()?;
        let root = store.registry_root()?;
        let known = store.catalog()?;
        let registered = known.iter().find(|(_, record)| {
            let registered = &record["source"];
            registered.get("path").is_none()
                && registered.get("sparsePaths").is_none()
                && (registered == &source || git::same_source(registered, &source))
        });
        let (market, manifest, checkout) = if let Some((market, record)) = registered {
            store
                .check_registered_marketplace(market, Some(record))
                .map_err(|error| error.message)?;
            let document = marketplace_document(&root, record, store.rules)?
                .ok_or("Git marketplace is unavailable")?;
            (market.clone(), document.manifest, None)
        } else {
            store.check_marketplace_registry(&root)?;
            let checkout = git::Checkout::fetch(&root, &source).await?;
            match checkout
                .path
                .join(".claude-plugin/marketplace.json")
                .symlink_metadata()
            {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    source[git::DIRECT_MARKETPLACE] =
                        json!(git::direct_marketplace_name(&source).await?);
                }
                Err(error) => {
                    return Err(format!("Cannot inspect Git marketplace manifest: {error}"));
                }
                Ok(_) => {}
            }
            let (_, manifest) = git_marketplace_document(&checkout.path, &source, store.rules)?;
            let market = marketplace_name(&manifest)?.to_owned();
            if known.contains_key(&market) {
                return Err(format!(
                    "Marketplace {market:?} is already registered from another source"
                ));
            }
            (market, manifest, Some(checkout))
        };
        let entries = manifest["plugins"]
            .as_array()
            .ok_or("Git marketplace needs a plugins array")?;
        let plugins: BTreeSet<_> = entries
            .iter()
            .map(|entry| {
                entry["name"]
                    .as_str()
                    .filter(|name| component(name))
                    .map(|name| format!("{name}@{market}"))
                    .ok_or("Git marketplace contains an invalid plugin name")
            })
            .collect::<Result<_, _>>()?;
        if plugins.is_empty() {
            return Err("The Git repository does not declare any plugins.".into());
        }
        if plugins.len() != entries.len() {
            return Err("Git marketplace contains duplicate plugin names".into());
        }
        let policy = initial
            .reload()
            .map_err(|error| format!("Cannot read managed settings: {error}"))?;
        if policy.sideload_flags_disabled() {
            return Err("Direct Git plugin installation is disabled by managed settings.".into());
        }
        let store = self.with_managed(&policy);
        if let Some(id) = plugins.first().filter(|_| plugins.len() == 1) {
            store
                .check_plugin_installable(id)
                .map_err(|error| error.message)?;
        }
        if let Some(checkout) = checkout {
            store
                .check_marketplace_source(&source)
                .map_err(|error| error.message)?;
            store
                .check_marketplace_is_writable(&market)
                .map_err(|error| error.message)?;
            store.register_marketplace(
                &market,
                &source,
                MarketplaceLocation::Git(checkout),
                WriteScope::User,
            )?;
            println!("Registered Git marketplace: {}", tui::safe_text(&market));
        }
        if plugins.len() != 1 {
            println!("The repository contains several plugins. Choose one to install.");
            for id in plugins {
                println!("  /plugin install {}", tui::safe_text(&id));
            }
            return Ok(None);
        }
        let id = plugins
            .into_iter()
            .next()
            .expect("one validated Git plugin");
        let result = store.install_plugin(&id, WriteScope::User).await;
        Self::report_install(&id, WriteScope::User, false, result, None)?;
        Ok(Some(id))
    }

    pub(crate) async fn update_in_session(
        self,
        id: &str,
        scope: WriteScope,
        settings: &'a Settings,
        trust_workspace: bool,
    ) -> Result<bool, String> {
        let store = self.with_managed(&settings.managed_plugins);
        let _mutation = store.lock_mutations()?;
        if settings.managed_plugins.plugin_state(id).is_some() {
            return Err(format!("Plugin {id:?} is locked by managed settings"));
        }
        let result = store
            .apply_plugin_update(
                id,
                Some(scope),
                super::super::install::DependencyPolicy::for_update(settings, trust_workspace),
            )
            .await?;
        println!("{}", tui::safe_text(&result.message()));
        Ok(result.changed || result.dependencies.has_additions())
    }
}
