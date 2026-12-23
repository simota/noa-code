use std::path::Path;

use noa_code_tools::LocalPlugin;
use serde_json::Value;

use super::super::{Installation, Store, component, marketplace_document, plugin_id, tui};
use super::{INSTALL_SCOPES, OfferFilter, SessionOffer};
use crate::plugins::{details, marketplace_entry, relative_plugin_directory};
use crate::settings::{Settings, managed::PluginPolicy};

impl<'a> Store<'a> {
    pub(crate) async fn offers_for_install(
        self,
        query: Option<&str>,
        settings: &'a Settings,
        trust_workspace: bool,
    ) -> Result<Vec<SessionOffer>, String> {
        if query.is_some_and(|name| !component(name) && plugin_id(name).is_none()) {
            return Err("Expected a plugin name or name@marketplace".into());
        }
        let filter = query.map_or(OfferFilter::Discover, OfferFilter::Plugin);
        let store = self.with_managed(&settings.managed_plugins);
        if let Some(id) = query.filter(|id| plugin_id(id).is_some()) {
            if let Some(warning) = store
                .refresh_qualified_install(id, settings, true)
                .await
                .map_err(|error| error.message)?
            {
                eprintln!("{}", tui::safe_text(&warning));
            }
            return store.session_offers(filter);
        }
        let offers = store.session_offers(filter)?;
        if query.is_none()
            || !offers.is_empty()
            || !settings.plugin_auto_updates_enabled()
            || super::super::refresh::install_refresh_disabled(settings)
        {
            return Ok(offers);
        }
        let markets = store.catalog()?;
        for (market, registration) in &markets {
            if super::super::refresh::remote_marketplace(&registration["source"])
                && super::super::automatic::marketplace_auto_updates(
                    market,
                    registration,
                    settings,
                    trust_workspace,
                )
                && store
                    .check_registered_marketplace(market, Some(registration))
                    .is_ok()
                && let Some(warning) = store
                    .refresh_install_marketplace(market, settings, true)
                    .await
                    .map_err(|error| error.message)?
            {
                eprintln!("{}", tui::safe_text(&warning));
            }
        }
        store.session_offers(filter)
    }

    pub(crate) fn marketplace_offers(
        self,
        name: &str,
        settings: &'a Settings,
    ) -> Result<Vec<SessionOffer>, String> {
        self.with_managed(&settings.managed_plugins)
            .session_offers(OfferFilter::Marketplace(name))
    }

    pub(crate) fn installation_inventory(
        self,
        id: &str,
        settings: &'a Settings,
    ) -> Result<String, String> {
        let store = self.with_managed(&settings.managed_plugins);
        let (name, market) = plugin_id(id).ok_or("Invalid plugin ID")?;
        store
            .check_plugin_installable(id)
            .map_err(|error| error.message)?;
        let markets = store.catalog()?;
        let registration = markets.get(market);
        store
            .check_registered_marketplace(market, registration)
            .map_err(|error| error.message)?;
        let registration = registration.ok_or("Marketplace is no longer registered")?;
        let document = marketplace_document(&store.registry_root()?, registration, store.rules)?
            .ok_or("Marketplace contents are unavailable")?;
        let entry = marketplace_entry(&document.manifest, name)?;
        if let Some(root) = document.root.as_deref()
            && let Ok(Some(path)) =
                relative_plugin_directory(root, &document.manifest, entry, store.rules)
        {
            let inventory =
                match LocalPlugin::load_marketplace(&path, name, Some(entry), store.rules, false) {
                    Ok(plugin) => details::install_inventory(&plugin, store.rules),
                    Err(error) => format!(
                        "Cannot load plugin components: {}",
                        tui::safe_text(&error.to_string())
                    ),
                };
            return Ok(inventory);
        }
        Ok(details::marketplace_inventory(entry))
    }

    pub(super) fn session_offers(
        self,
        filter: OfferFilter<'_>,
    ) -> Result<Vec<SessionOffer>, String> {
        let marketplace = match filter {
            OfferFilter::Marketplace(name) => Some(name),
            _ => None,
        };
        let installed = self.installations()?;
        let mut offers = Vec::new();
        for offer in self.list_offers(&[], marketplace)? {
            let id = offer["pluginId"].as_str().expect("marketplace offer ID");
            if let OfferFilter::Plugin(query) = filter
                && query != id
                && offer["name"] != query
            {
                continue;
            }
            let installs: Vec<_> = installed
                .get(id)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Installation::parse)
                .filter(|install| install.applies(self.cwd, self.sources))
                .collect();
            if matches!(filter, OfferFilter::Discover) && !installs.is_empty() {
                continue;
            }
            let scopes = INSTALL_SCOPES
                .into_iter()
                .filter(|scope| {
                    !installs
                        .iter()
                        .any(|install| install.scope == scope.record_scope())
                })
                .collect();
            let suggested_topic = matches!(filter, OfferFilter::Discover)
                .then(|| offer.get("noaRelevance"))
                .flatten()
                .and_then(|relevance| relevance_matches(relevance, self.cwd, &[], &[]));
            offers.push(SessionOffer {
                id: id.to_owned(),
                description: offer["description"].as_str().map(str::to_owned),
                scopes,
                installed: !installs.is_empty(),
                suggested_topic,
            });
        }
        if matches!(filter, OfferFilter::Discover) {
            offers.sort_by_key(|offer| offer.suggested_topic.is_none());
        }
        Ok(offers)
    }

    pub(crate) fn plugin_suggestion_tips(
        self,
        policy: &'a PluginPolicy,
        files_read: &[&str],
        cli_commands: &[&str],
    ) -> Result<Vec<String>, String> {
        let store = self.with_managed(policy);
        let installed = store.installations()?;
        let mut tips = Vec::new();
        for offer in store.list_offers(&[], None)? {
            let Some(id) = offer["pluginId"].as_str() else {
                continue;
            };
            let is_installed = installed
                .get(id)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Installation::parse)
                .any(|install| install.applies(self.cwd, self.sources));
            if is_installed {
                continue;
            }
            if let Some(topic) = offer.get("noaRelevance").and_then(|relevance| {
                relevance_matches(relevance, self.cwd, files_read, cli_commands)
            }) {
                tips.push(format!(
                    "Tip: Consider installing {id} for {topic}: /plugin install {id}"
                ));
            }
        }
        Ok(tips)
    }
}

fn relevance_matches(
    relevance: &Value,
    cwd: &Path,
    files_read: &[&str],
    cli_commands: &[&str],
) -> Option<String> {
    let topic = relevance["topic"]
        .as_str()
        .map(str::trim)
        .filter(|topic| !topic.is_empty())?;
    let signals = relevance["signals"].as_object()?;
    let cwd_text = cwd.to_string_lossy();
    let cwd_hit = signals
        .get("cwd")
        .and_then(Value::as_array)
        .is_some_and(|patterns| {
            patterns
                .iter()
                .filter_map(Value::as_str)
                .any(|pattern| glob_matches(pattern, &cwd_text))
        });
    let file_hit = signals
        .get("filesRead")
        .and_then(Value::as_array)
        .is_some_and(|patterns| {
            patterns
                .iter()
                .filter_map(Value::as_str)
                .any(|pattern| files_read.iter().any(|file| glob_matches(pattern, file)))
        });
    let cli_hit = signals
        .get("cli")
        .and_then(Value::as_array)
        .is_some_and(|commands| {
            commands.iter().filter_map(Value::as_str).any(|expected| {
                cli_commands
                    .iter()
                    .any(|actual| actual.eq_ignore_ascii_case(expected))
            })
        });
    (cwd_hit || file_hit || cli_hit).then(|| topic.to_owned())
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_slice(&p, &t)
}

fn glob_match_slice(pattern: &[char], text: &[char]) -> bool {
    match pattern.first() {
        None => text.is_empty(),
        Some('*') if pattern.get(1) == Some(&'*') => {
            let rest = if pattern.get(2) == Some(&'/') {
                &pattern[3..]
            } else {
                &pattern[2..]
            };
            if glob_match_slice(rest, text) {
                return true;
            }
            if pattern.get(2) == Some(&'/') {
                for index in 0..text.len() {
                    if text[index] == '/' && glob_match_slice(rest, &text[index + 1..]) {
                        return true;
                    }
                }
                false
            } else {
                !text.is_empty() && glob_match_slice(pattern, &text[1..])
            }
        }
        Some('*') => {
            let rest = &pattern[1..];
            if glob_match_slice(rest, text) {
                return true;
            }
            !text.is_empty() && text[0] != '/' && glob_match_slice(pattern, &text[1..])
        }
        Some('?') => {
            !text.is_empty() && text[0] != '/' && glob_match_slice(&pattern[1..], &text[1..])
        }
        Some(ch) => {
            !text.is_empty() && text[0] == *ch && glob_match_slice(&pattern[1..], &text[1..])
        }
    }
}
