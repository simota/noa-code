use std::io::{self, IsTerminal};
use std::path::Path;

use serde_json::Value;

use crate::plugin_reload::{PluginList, PluginReload, plugin_menu, plugin_menu_with_details};
use crate::{plugins, settings, tui};

impl PluginReload<'_> {
    pub(crate) fn toggle(
        &self,
        name: &str,
        action: plugins::Action,
        rich: bool,
    ) -> Result<(), String> {
        let before = if matches!(action, plugins::Action::Enable) {
            self.enabled_before_setup(&self.load_settings()?)
        } else {
            None
        };
        self.store().toggle_in_session(action, name, || {
            self.load_settings()
                .map(|settings| self.discover(&settings))
        })?;
        self.configure_newly_enabled(before, rich);
        Ok(())
    }

    pub(crate) async fn manage(
        &self,
        command: plugins::SessionEdit<'_>,
        rich: bool,
        has_history: bool,
        typed_git_install: bool,
    ) -> String {
        if let plugins::SessionEdit::Install(Some(query), None) = command {
            match plugins::direct_git_source(query) {
                Ok(Some(source)) => {
                    if !typed_git_install || !io::stdin().is_terminal() {
                        return "Type /plugin install in the terminal, then type or paste the Git address.".into();
                    }
                    return Box::pin(self.install_direct_git(source, rich, has_history)).await;
                }
                Ok(None) => {}
                Err(error) => return tui::safe_text(&error),
            }
        }
        let open = matches!(command, plugins::SessionEdit::Manage);
        let result = match command {
            plugins::SessionEdit::Manage => Ok(None),
            plugins::SessionEdit::Toggle(action, name) => self
                .toggle(name, action, rich)
                .map(|()| Some(name.to_owned())),
            plugins::SessionEdit::Install(query, source) => {
                self.prompt_install(query, source, rich).await
            }
            plugins::SessionEdit::Uninstall(name) => self.prompt_uninstall(name, rich),
        };
        let preferred = match result {
            Ok(preferred) if preferred.is_some() || open => preferred,
            Ok(_) => return String::new(),
            Err(error) => return tui::safe_text(&error),
        };
        let mut changed = preferred.is_some();
        if (open || rich)
            && let Err(error) = self
                .installed_menu(
                    preferred.as_deref(),
                    rich,
                    &mut changed,
                    &mut PluginList::default(),
                )
                .await
        {
            println!("{}", tui::safe_text(&error));
        }
        if changed {
            self.reload(false, has_history).await
        } else {
            String::new()
        }
    }

    async fn install_direct_git(&self, source: Value, rich: bool, has_history: bool) -> String {
        let settings = match self.load_settings() {
            Ok(settings) => settings,
            Err(error) => return tui::safe_text(&error),
        };
        let before = self.enabled_before_setup(&settings);
        match self.store().install_direct_git(source, &settings).await {
            Ok(Some(_)) => {
                self.configure_newly_enabled(before, rich);
                self.reload(false, has_history).await
            }
            Ok(None) => String::new(),
            Err(error) => tui::safe_text(&error),
        }
    }

    async fn prompt_install(
        &self,
        query: Option<&str>,
        source: Option<&Path>,
        rich: bool,
    ) -> Result<Option<String>, String> {
        let store = self.store();
        let qualified = if let Some(source) = source {
            let name = query.expect("marketplace shortcuts include a plugin name");
            let marketplace = store.prepare_session_marketplace(name, source)?;
            let market = if let Some(known) = marketplace.known {
                known
            } else {
                let options = ["Register marketplace", "Cancel"];
                if plugin_menu("Add this marketplace to user settings?", &options, 0, rich)
                    .map_err(|error| error.to_string())?
                    != Some(0)
                {
                    return Ok(None);
                }
                store.register_session_marketplace(marketplace).await?
            };
            Some(format!("{name}@{market}"))
        } else {
            None
        };
        let query = qualified.as_deref().or(query);
        let settings = self.load_settings()?;
        let offers = store
            .offers_for_install(query, &settings, self.trust_workspace)
            .await?;
        if offers.is_empty() {
            return Err(query.map_or_else(
                || "No plugins available from your configured marketplaces.".into(),
                |plugin| format!("Plugin {plugin} is not available in a configured marketplace"),
            ));
        }
        let options: Vec<_> = offers
            .iter()
            .map(|offer| (offer.id.as_str(), offer.description.as_deref()))
            .collect();
        let mut filter = String::new();
        let mut selected = 0;
        loop {
            let index = if query.is_some() && offers.len() == 1 {
                0
            } else {
                let Some(index) = tui::select_searchable_menu_item(
                    "Available plugins",
                    &options,
                    selected,
                    &mut filter,
                    rich,
                )
                .map_err(|error| error.to_string())?
                else {
                    return Ok(None);
                };
                index
            };
            selected = index;
            let offer = &offers[index];
            if offer.scopes.is_empty() {
                return Err(format!(
                    "Plugin {} is already installed at all scopes.",
                    offer.id
                ));
            }
            if self.review_plugin_install(offer, &settings, rich).await? {
                return Ok(Some(offer.id.clone()));
            }
            if query.is_some() {
                return Ok(None);
            }
        }
    }

    pub(crate) async fn review_plugin_install(
        &self,
        offer: &plugins::SessionOffer,
        settings: &settings::Settings,
        rich: bool,
    ) -> Result<bool, String> {
        let mut options: Vec<_> = offer
            .scopes
            .iter()
            .map(|scope| scope.install_label())
            .collect();
        options.push(if options.is_empty() { "Back" } else { "Cancel" });
        let mut details = offer.review(&settings.managed_plugins);
        details.push_str("\n\n");
        details.push_str(&self.store().installation_inventory(&offer.id, settings)?);
        let Some(scope) = plugin_menu_with_details(&offer.id, Some(&details), &options, 0, rich)
            .map_err(|error| error.to_string())?
            .and_then(|choice| offer.scopes.get(choice).copied())
        else {
            return Ok(false);
        };
        let policy = settings
            .managed_plugins
            .reload()
            .map_err(|error| format!("Cannot read managed settings: {error}"))?;
        let before = self.enabled_before_setup(settings);
        self.store()
            .install_in_session(&offer.id, scope, &policy)
            .await?;
        self.configure_newly_enabled(before, rich);
        Ok(true)
    }

    pub(crate) fn prompt_uninstall(
        &self,
        name: &str,
        rich: bool,
    ) -> Result<Option<String>, String> {
        let store = self.store();
        let read_policy = || {
            self.managed_plugins
                .reload()
                .map_err(|error| format!("Cannot read managed settings: {error}"))
        };
        let policy = read_policy()?;
        let target = store.removal_target(name, &policy)?;
        if target.project_enabled {
            let mut options = Vec::new();
            if self.sources.local && policy.plugin_state(&target.id).is_none() {
                options.push("Disable for me");
            }
            options.extend(["Uninstall for everyone", "Cancel"]);
            let title = format!("{} is enabled for this project", target.id);
            let selected = plugin_menu(&title, &options, 0, rich)
                .map_err(|error| error.to_string())?
                .map(|index| options[index]);
            match selected {
                Some("Disable for me") => {
                    let policy = read_policy()?;
                    let changed = store.disable_for_me(&target, &policy, || {
                        self.load_settings()
                            .map(|settings| self.discover(&settings))
                    })?;
                    return Ok(changed.then_some(target.id));
                }
                Some("Uninstall for everyone") => {}
                _ => return Ok(None),
            }
        }
        if !target.has_installation() {
            store.uninstall_in_session(&target, true, &read_policy()?)?;
            return Ok(Some(target.id));
        }
        let title = format!("Uninstall {} from {} scope?", target.id, target.scope());
        let options = [
            "Uninstall · delete saved data if this is the last installation",
            "Uninstall · keep saved data",
            "Cancel",
        ];
        let keep_data =
            match plugin_menu(&title, &options, 0, rich).map_err(|error| error.to_string())? {
                Some(0) => false,
                Some(1) => true,
                _ => return Ok(None),
            };
        store.uninstall_in_session(&target, keep_data, &read_policy()?)?;
        Ok(Some(target.id))
    }
}
