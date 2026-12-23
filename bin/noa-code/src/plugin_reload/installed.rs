use std::collections::BTreeMap;
use std::io::{self, IsTerminal};

use crate::plugin_reload::{PluginList, PluginReload, plugin_menu, plugin_menu_with_details};
use crate::{plugins, settings, tui};

impl PluginReload<'_> {
    pub(crate) async fn installed_menu(
        &self,
        preferred: Option<&str>,
        rich: bool,
        changed: &mut bool,
        list: &mut PluginList,
    ) -> Result<(), String> {
        if !io::stdin().is_terminal() {
            return Err("The plugin menu requires an interactive terminal.".into());
        }
        let mut preferred = preferred.map(str::to_owned);
        let mut failure = None;
        let removals: Vec<_> = self
            .marketplace_removals
            .iter()
            .map(|id| format!("{id} · Uninstalled by marketplace"))
            .collect();
        loop {
            let settings = self.load_settings()?;
            let mut entries = self
                .discover(&settings)
                .installed_for_session(self.cwd, self.sources);
            if entries.is_empty() && removals.is_empty() {
                if list.tab.is_some() {
                    list.select(
                        ("Installed plugins", Some("No plugins installed.")),
                        &[],
                        false,
                        rich,
                    )?;
                } else {
                    println!("No plugins installed.");
                }
                return Ok(());
            }
            let favorites = if list.controls.can_favorite {
                match self.store().favorites() {
                    Ok(favorites) => favorites,
                    Err(error) => {
                        failure.get_or_insert_with(|| {
                            tui::safe_text(&error).replace(['\n', '\t'], " ")
                        });
                        Default::default()
                    }
                }
            } else {
                Default::default()
            };
            let grouped = list.tab.is_some();
            entries
                .sort_by_key(|entry| (grouped && !entry.enabled, !favorites.contains(&entry.id)));
            for entry in &mut entries {
                if favorites.contains(&entry.id) {
                    entry.label.push_str(" · favorite");
                }
            }
            let first_disabled = if grouped {
                entries.partition_point(|entry| entry.enabled)
            } else {
                entries.len()
            };
            let disabled_count = entries.len() - first_disabled;
            let expanded = list.controls.disabled.is_some_and(|group| group.expanded);
            list.controls.disabled = (disabled_count != 0).then_some(tui::DisabledPluginGroup {
                header: removals.len() + first_disabled,
                expanded,
            });
            let disabled = list.controls.disabled;
            if let Some(name) = preferred.take()
                && let Some(index) = entries.iter().position(|entry| {
                    entry.id == name
                        || entry
                            .id
                            .split_once('@')
                            .is_some_and(|(short, _)| short == name.as_str())
                })
            {
                let index = index + removals.len();
                list.selected = match disabled {
                    Some(group)
                        if index >= group.header
                            && !group.expanded
                            && list.filter.trim().is_empty() =>
                    {
                        group.header
                    }
                    Some(group) if index >= group.header => index + 1,
                    _ => index,
                };
            }
            let title = if rich && list.controls.can_favorite && !tui::screen_reader::enabled() {
                "Installed plugins · ↑/↓ select · Space toggles · f favorites"
            } else if rich && list.controls.can_toggle && !tui::screen_reader::enabled() {
                "Installed plugins · ↑/↓ select · Space toggles"
            } else if rich {
                "Installed plugins · Enter opens · Esc closes"
            } else {
                "Installed plugins"
            };
            let title = failure.take().unwrap_or_else(|| title.to_owned());
            let chosen = {
                let descriptions = self.store().installed_descriptions(&entries, &settings);
                let mut options: Vec<_> = removals
                    .iter()
                    .map(|label| (label.as_str(), None))
                    .chain(
                        entries
                            .iter()
                            .zip(&descriptions)
                            .map(|(entry, description)| {
                                (entry.label.as_str(), description.as_deref())
                            }),
                    )
                    .collect();
                let group_label = disabled.map(|group| {
                    let action = if group.expanded { "collapse" } else { "expand" };
                    format!("Disabled plugins ({disabled_count}) · {action}")
                });
                if let (Some(group), Some(label)) = (disabled, &group_label) {
                    options.insert(group.header, (label, None));
                }
                let attention = (!removals.is_empty()).then_some("Needs attention");
                list.select((&title, attention), &options, true, rich)?
            };
            let shortcut = list
                .controls
                .shortcut
                .take_if(|shortcut| !matches!(shortcut, tui::PluginShortcut::SwitchTab(..)));
            let row = match shortcut {
                Some(tui::PluginShortcut::Toggle(index) | tui::PluginShortcut::Favorite(index)) => {
                    Some(index)
                }
                _ => chosen,
            };
            let Some(row) = row else {
                return Ok(());
            };
            list.selected = row;
            if let Some(label) = removals.get(row) {
                if shortcut.is_none() {
                    plugin_menu_with_details(
                        label,
                        Some("The marketplace removed this plugin and requested automatic uninstall."),
                        &["Back"],
                        0,
                        rich,
                    )
                    .map_err(|error| error.to_string())?;
                }
                continue;
            }
            if let Some(group) = &mut list.controls.disabled
                && row == group.header
            {
                group.expanded = !group.expanded;
                continue;
            }
            let index = row
                - removals.len()
                - usize::from(disabled.is_some_and(|group| row > group.header));
            let entry = &entries[index];
            if let Some(action) = shortcut {
                preferred = Some(entry.id.clone());
                let edit = match action {
                    tui::PluginShortcut::Toggle(_) => self.toggle_installed(entry, rich),
                    tui::PluginShortcut::Favorite(_) => {
                        self.store().toggle_favorite(&entry.id).map(|()| false)
                    }
                    tui::PluginShortcut::SwitchTab(..) => {
                        unreachable!("tab changes are handled by the panel")
                    }
                };
                match edit {
                    Ok(updated) => *changed |= updated,
                    Err(error) => failure = Some(tui::safe_text(&error).replace(['\n', '\t'], " ")),
                }
                continue;
            }
            let mut actions = Vec::new();
            if entry.writable {
                actions.push(if entry.enabled {
                    "Disable plugin"
                } else {
                    "Enable plugin"
                });
                actions.push("Uninstall plugin");
            }
            if entry.update_scope.is_some() {
                actions.push("Update now");
            }
            let configurable = self
                .sources
                .user
                .then(|| self.store().configuration_plugin(entry, &settings).ok())
                .flatten()
                .filter(|plugin| !plugin.user_config_fields().is_empty());
            let configure_index = actions.len();
            if configurable.is_some() {
                actions.push("Configure options");
            }
            let mcp_servers = self
                .mcp
                .map_or_else(Vec::new, |mcp| mcp.plugin_menu_entries(&entry.install_path));
            let mcp_index = actions.len();
            actions.extend(mcp_servers.iter().map(|(_, label)| label.as_str()));
            actions.push("Back");
            let choice =
                plugin_menu(&entry.label, &actions, 0, rich).map_err(|error| error.to_string())?;
            let edit = match (choice, entry.update_scope, configurable) {
                (Some(0), _, _) if entry.writable => {
                    preferred = Some(entry.id.clone());
                    self.toggle_installed(entry, rich)
                }
                (Some(1), _, _) if entry.writable => self
                    .prompt_uninstall(&entry.id, rich)
                    .map(|id| id.is_some()),
                (Some(2), Some(scope), _) => {
                    let settings = self.load_settings()?;
                    self.store()
                        .update_in_session(&entry.id, scope, &settings, self.trust_workspace)
                        .await
                }
                (Some(index), _, Some(plugin)) if index == configure_index => {
                    self.edit_plugin_options(entry, &plugin, &settings, rich)
                }
                (Some(index), _, _) => {
                    let Some((server, _)) = index
                        .checked_sub(mcp_index)
                        .and_then(|offset| mcp_servers.get(offset))
                    else {
                        continue;
                    };
                    let Some(mcp) = self.mcp else {
                        continue;
                    };
                    mcp.manage_server(server, rich)
                        .await
                        .map(|()| false)
                        .map_err(|error| error.to_string())
                }
                _ => continue,
            };
            match edit {
                Ok(updated) => *changed |= updated,
                Err(error) => failure = Some(tui::safe_text(&error).replace(['\n', '\t'], " ")),
            }
        }
    }

    fn toggle_installed(
        &self,
        entry: &plugins::InstalledPlugin,
        rich: bool,
    ) -> Result<bool, String> {
        if !entry.writable {
            return Err(format!(
                "{} cannot be enabled or disabled in this session.",
                entry.id
            ));
        }
        let action = if entry.enabled {
            plugins::Action::Disable
        } else {
            plugins::Action::Enable
        };
        self.toggle(&entry.id, action, rich).map(|()| true)
    }

    pub(crate) fn enabled_before_setup(
        &self,
        settings: &settings::Settings,
    ) -> Option<BTreeMap<String, bool>> {
        (self.sources.user && self.config.is_some() && io::stdin().is_terminal()).then(|| {
            self.discover(settings)
                .installed_for_session(self.cwd, self.sources)
                .into_iter()
                .map(|entry| (entry.id, entry.enabled))
                .collect()
        })
    }

    pub(crate) fn configure_newly_enabled(
        &self,
        before: Option<BTreeMap<String, bool>>,
        rich: bool,
    ) {
        let Some(before) = before else {
            return;
        };
        let settings = match self.load_settings() {
            Ok(settings) => settings,
            Err(error) => {
                eprintln!("Cannot load plugin settings: {}", tui::safe_text(&error));
                return;
            }
        };
        let store = self.store();
        let catalog = self.discover(&settings);
        for entry in catalog.installed_for_session(self.cwd, self.sources) {
            if !entry.enabled || before.get(&entry.id).copied().unwrap_or(false) {
                continue;
            }
            let Ok(plugin) = store.configuration_plugin(&entry, &settings) else {
                continue;
            };
            let Ok(managed) = store.managed_plugin_options(&entry.id, &settings) else {
                continue;
            };
            if !plugin.user_config_fields().iter().any(|(key, field)| {
                field["sensitive"] != true
                    && !managed
                        .as_ref()
                        .is_some_and(|values| values.contains_key(key))
                    && !plugin.user_config_values().contains_key(key)
            }) {
                continue;
            }
            match self.edit_plugin_options(&entry, &plugin, &settings, rich) {
                Ok(true) => (),
                Ok(false) => println!(
                    "You can finish configuring {} from /plugin manage.",
                    tui::safe_text(&entry.id)
                ),
                Err(error) => eprintln!(
                    "Cannot configure {}: {}",
                    tui::safe_text(&entry.id),
                    tui::safe_text(&error)
                ),
            }
        }
    }
}
