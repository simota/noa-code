use std::path::Path;

use serde_json::{Value, json};

use super::{MarketplaceCommand, Store, WriteScope, component, git, plugin_id, tui};
use crate::settings::managed::PluginPolicy;

mod configuration;
mod install_actions;
mod offers;
mod removal;
#[cfg(test)]
mod tests;

pub(crate) struct SessionOffer {
    pub id: String,
    pub description: Option<String>,
    pub scopes: Vec<WriteScope>,
    pub installed: bool,
    pub suggested_topic: Option<String>,
}

#[derive(Clone, Copy)]
enum OfferFilter<'a> {
    Discover,
    Plugin(&'a str),
    Marketplace(&'a str),
}

impl SessionOffer {
    pub(crate) fn review(&self, policy: &PluginPolicy) -> String {
        let display =
            |text: &str| tui::safe_text(&tui::strip_terminal_escapes(text)).replace('\t', " ");
        let mut details = self.description.as_deref().map(display).unwrap_or_default();
        if !details.is_empty() {
            details.push_str("\n\n");
        }
        details.push_str(
            "Plugins can execute code with access to your files and shell. Review the plugin and its marketplace before installing or updating it.",
        );
        if let Some(message) = policy.plugin_trust_message() {
            details.push_str("\n\n");
            details.push_str(&display(message));
        }
        details
    }
}

pub(crate) struct SessionMarketplace {
    pub known: Option<String>,
    source: Value,
}

#[derive(PartialEq)]
pub(crate) struct RemovalTarget {
    pub id: String,
    pub project_enabled: bool,
    scope: WriteScope,
    record: Option<Value>,
}

pub(crate) struct MarketplaceRemoval {
    pub name: String,
    pub plugin_count: usize,
    snapshot: Value,
}

impl RemovalTarget {
    pub fn scope(&self) -> &'static str {
        self.scope.record_scope().label()
    }

    pub(crate) fn has_installation(&self) -> bool {
        self.record.is_some()
    }
}

const INSTALL_SCOPES: [WriteScope; 3] = [WriteScope::User, WriteScope::Project, WriteScope::Local];

impl WriteScope {
    pub(crate) fn install_label(self) -> &'static str {
        match self {
            Self::User => "Install for you (user scope)",
            Self::Project => "Install for everyone in this project (project scope)",
            Self::Local => "Install for you in this project (local scope)",
        }
    }
}

impl<'a> Store<'a> {
    pub(crate) async fn add_marketplace_in_session(self, source: &Path) -> Result<(), String> {
        let _mutation = self.lock_mutations()?;
        self.marketplace(MarketplaceCommand::Add {
            source: source.to_owned(),
            scope: WriteScope::User,
            sparse: Vec::new(),
            json: false,
        })
        .await
    }

    pub(crate) async fn update_marketplace_in_session(self, name: &str) -> Result<(), String> {
        let _mutation = self.lock_mutations()?;
        self.marketplace(MarketplaceCommand::Update {
            name: Some(name.to_owned()),
            json: false,
        })
        .await
    }

    pub(crate) fn prepare_marketplace_removal(
        self,
        name: &str,
    ) -> Result<MarketplaceRemoval, String> {
        if !component(name) || name == "anthropic-plugin-directory" {
            return Err("Invalid or reserved marketplace name".into());
        }
        self.check_marketplace_is_writable(name)
            .map_err(|error| error.message)?;
        let markets = self.catalog()?;
        let record = markets.get(name);
        let mut declarations = Vec::new();
        for scope in INSTALL_SCOPES {
            if let Some(declaration) = self.read_scope(scope)?["extraKnownMarketplaces"].get(name) {
                declarations.push((scope.record_scope().label(), declaration.clone()));
            }
        }
        if record.is_none() && declarations.is_empty() {
            return Err(format!("Marketplace '{name}' not found"));
        }
        let plugins: Vec<_> = self
            .installations()?
            .into_iter()
            .filter(|(id, _)| plugin_id(id).is_some_and(|(_, market)| market == name))
            .collect();
        Ok(MarketplaceRemoval {
            name: name.to_owned(),
            plugin_count: plugins.len(),
            snapshot: json!({"registration":record,"declarations":declarations,"plugins":plugins}),
        })
    }

    pub(crate) fn remove_marketplace_in_session(
        self,
        removal: &MarketplaceRemoval,
    ) -> Result<(), String> {
        let _mutation = self.lock_mutations()?;
        if self.prepare_marketplace_removal(&removal.name)?.snapshot != removal.snapshot {
            return Err(
                "Marketplace registration or installations changed. Open the removal menu again."
                    .into(),
            );
        }
        self.remove_marketplace(&removal.name, None, false)
    }

    pub(crate) fn prepare_session_marketplace(
        self,
        plugin: &str,
        path: &Path,
    ) -> Result<SessionMarketplace, String> {
        if !component(plugin) {
            return Err("--marketplace needs the plugin's bare name".into());
        }
        let source = self
            .marketplace_source(path)
            .map_err(|error| error.message)?;
        self.check_marketplace_source(&source)
            .map_err(|error| error.message)?;
        let matched = self.catalog()?.into_iter().find(|(_, registration)| {
            let registered = &registration["source"];
            registered == &source || git::same_source(registered, &source)
        });
        let known = if let Some((name, registration)) = matched {
            self.check_registered_marketplace(&name, Some(&registration))
                .map_err(|error| error.message)?;
            Some(name)
        } else {
            None
        };
        Ok(SessionMarketplace { known, source })
    }

    pub(crate) async fn register_session_marketplace(
        self,
        marketplace: SessionMarketplace,
    ) -> Result<String, String> {
        let _mutation = self.lock_mutations()?;
        let added = self
            .add_marketplace(&marketplace.source, None)
            .await
            .map_err(|error| error.message)?;
        if !added.existing {
            println!("{}", tui::safe_text(&added.message(WriteScope::User)));
        }
        Ok(added.name)
    }
}
