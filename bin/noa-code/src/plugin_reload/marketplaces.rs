use std::io::{self, IsTerminal, Write};
use std::path::Path;

use crate::approval_dialog::terminal_reply;
use crate::plugin_reload::{PluginList, PluginReload, plugin_menu};
use crate::{plugins, tui};

impl PluginReload<'_> {
    pub(crate) async fn marketplace_edit(
        &self,
        command: plugins::MarketplaceEdit<'_>,
        rich: bool,
        has_history: bool,
    ) -> String {
        let mut changed = false;
        let result = match command {
            plugins::MarketplaceEdit::Add(source) => {
                self.prompt_marketplace_source(source, rich).await
            }
            plugins::MarketplaceEdit::Update(Some(name)) => {
                self.store().update_marketplace_in_session(name).await
            }
            plugins::MarketplaceEdit::Remove(Some(name)) => self
                .confirm_marketplace_removal(name, rich)
                .map(|confirmed| changed = confirmed),
            plugins::MarketplaceEdit::Open
            | plugins::MarketplaceEdit::Update(None)
            | plugins::MarketplaceEdit::Remove(None) => Ok(()),
        };
        if let Err(error) = result {
            return tui::safe_text(&error);
        }
        let (open, preferred) = match command {
            plugins::MarketplaceEdit::Update(name) => (rich || name.is_none(), name),
            plugins::MarketplaceEdit::Open | plugins::MarketplaceEdit::Remove(None) => (true, None),
            _ => (false, None),
        };
        if open
            && let Err(error) = self
                .marketplaces_menu(preferred, rich, &mut changed, &mut PluginList::default())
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

    async fn prompt_marketplace_source(
        &self,
        source: Option<&Path>,
        rich: bool,
    ) -> Result<(), String> {
        if let Some(source) = source {
            return self.store().add_marketplace_in_session(source).await;
        }
        let stdin = io::stdin();
        if !stdin.is_terminal() {
            return Err("Entering a marketplace source requires an interactive terminal.".into());
        }
        eprint!("Marketplace source (Enter cancels): ");
        io::stderr().flush().map_err(|error| error.to_string())?;
        if let Some(source) = terminal_reply(&stdin, rich).map_err(|error| error.to_string())?
            && !source.trim().is_empty()
        {
            self.store()
                .add_marketplace_in_session(Path::new(source.trim()))
                .await?;
        }
        Ok(())
    }

    fn confirm_marketplace_removal(&self, name: &str, rich: bool) -> Result<bool, String> {
        let store = self.store();
        let removal = store.prepare_marketplace_removal(name)?;
        let title = if removal.plugin_count == 0 {
            format!("Remove marketplace {}?", removal.name)
        } else {
            format!(
                "Remove marketplace {} and uninstall {} installed plugin(s)?",
                removal.name, removal.plugin_count
            )
        };
        let action = if removal.plugin_count == 0 {
            "Remove marketplace"
        } else {
            "Remove marketplace, installed plugins, and their saved data"
        };
        let choice =
            plugin_menu(&title, &[action, "Cancel"], 0, rich).map_err(|error| error.to_string())?;
        if choice == Some(0) {
            store.remove_marketplace_in_session(&removal)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(crate) async fn marketplaces_menu(
        &self,
        mut preferred: Option<&str>,
        rich: bool,
        changed: &mut bool,
        list: &mut PluginList,
    ) -> Result<(), String> {
        let mut failure = None;
        loop {
            let names = match self.store().marketplace_names() {
                Ok(names) => names,
                Err(error) if list.tab.is_some() => {
                    list.select(("Marketplaces", Some(&error)), &[], false, rich)?;
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            let mut rows = vec![("Add marketplace", None)];
            rows.extend(names.iter().map(|name| (name.as_str(), None)));
            if let Some(name) = preferred.take()
                && let Some(index) = names.iter().position(|current| current == name)
            {
                list.selected = index + 1;
            }
            let title = failure.take().unwrap_or_else(|| "Marketplaces".to_owned());
            let Some(index) = list.select((&title, None), &rows, false, rich)? else {
                return Ok(());
            };
            let result = if index == 0 {
                self.prompt_marketplace_source(None, rich).await
            } else {
                let name = &names[index - 1];
                let settings = self.load_settings()?;
                let store = self.store();
                let auto_update =
                    store.session_auto_update(name, &settings, self.trust_workspace)?;
                let mut actions = vec!["Update marketplace", "Remove marketplace"];
                if let Some(enabled) = auto_update {
                    actions.push(if enabled {
                        "Turn auto-update off"
                    } else {
                        "Turn auto-update on"
                    });
                }
                let browse = actions.len();
                actions.extend(["Browse plugins", "Back"]);
                let choice = plugin_menu(&tui::safe_text(name), &actions, 0, rich)
                    .map_err(|error| error.to_string())?;
                match (choice, auto_update) {
                    (Some(0), _) => store
                        .update_marketplace_from_panel(name, &settings, self.trust_workspace)
                        .await
                        .map(|report| {
                            println!("Successfully updated marketplace: {}", tui::safe_text(name));
                            *changed |= !report.updated.is_empty() || !report.notices.is_empty();
                            for id in report.updated {
                                println!("Updated plugin: {}", tui::safe_text(&id));
                            }
                            for notice in report.notices {
                                println!("{}", tui::safe_text(&notice));
                            }
                            for id in report.skipped {
                                println!("Update {} individually.", tui::safe_text(&id));
                            }
                            for error in report.errors {
                                eprintln!("Cannot update {}", tui::safe_text(&error));
                            }
                        }),
                    (Some(1), _) => self
                        .confirm_marketplace_removal(name, rich)
                        .map(|confirmed| *changed |= confirmed),
                    (Some(2), Some(enabled)) => store.set_session_auto_update(
                        name,
                        !enabled,
                        &settings,
                        self.trust_workspace,
                    ),
                    (Some(index), _) if index == browse => {
                        Box::pin(self.browse_marketplace(name, rich, changed)).await
                    }
                    _ => continue,
                }
            };
            if let Err(error) = result {
                failure = Some(tui::safe_text(&error).replace(['\n', '\t'], " "));
            }
        }
    }

    async fn browse_marketplace(
        &self,
        name: &str,
        rich: bool,
        changed: &mut bool,
    ) -> Result<(), String> {
        let title = format!("Plugins in {}", tui::safe_text(name));
        let mut selected = 0;
        let mut filter = String::new();
        loop {
            let settings = self.load_settings()?;
            let offers = self.store().marketplace_offers(name, &settings)?;
            if offers.is_empty() {
                return Err(format!("No available plugins in marketplace {name:?}."));
            }
            let labels: Vec<_> = offers
                .iter()
                .map(|offer| {
                    if offer.installed {
                        format!("{} · installed", offer.id)
                    } else {
                        offer.id.clone()
                    }
                })
                .collect();
            let options: Vec<_> = labels
                .iter()
                .zip(&offers)
                .map(|(label, offer)| (label.as_str(), offer.description.as_deref()))
                .chain([("Back", None)])
                .collect();
            let Some(index) =
                tui::select_searchable_menu_item(&title, &options, selected, &mut filter, rich)
                    .map_err(|error| error.to_string())?
            else {
                return Ok(());
            };
            let Some(offer) = offers.get(index) else {
                return Ok(());
            };
            selected = index;
            *changed |= self.review_plugin_install(offer, &settings, rich).await?;
        }
    }
}
