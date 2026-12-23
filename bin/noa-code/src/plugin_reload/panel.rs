use std::io::{self, IsTerminal};

use crate::plugin_reload::{PluginList, PluginReload, PluginTab, plugin_menu_with_details};
use crate::{plugins, print_input, settings, tui};

impl PluginReload<'_> {
    pub(crate) fn load_settings(&self) -> Result<settings::Settings, String> {
        let explicit = self.explicit.map(settings::read_override).transpose()?;
        let policy = self
            .managed_plugins
            .reload()
            .map_err(|error| format!("Cannot read managed settings: {error}"))?;
        settings::Settings::load_for_launch(
            self.cwd,
            self.config,
            self.sources,
            explicit,
            policy,
            self.mode,
        )
    }

    pub(crate) fn discover(&self, settings: &settings::Settings) -> plugins::Catalog {
        let sources = self.sdk_sources.lock().expect("SDK plugin sources");
        self.discover_with_sources(settings, &sources)
    }

    pub(crate) fn discover_with_sources(
        &self,
        settings: &settings::Settings,
        added: &[print_input::PluginSource],
    ) -> plugins::Catalog {
        let roots: Vec<_> = self
            .roots
            .iter()
            .cloned()
            .chain(added.iter().map(|source| source.path.clone()))
            .collect();
        let skip_mcp = added
            .iter()
            .filter(|source| source.skip_mcp)
            .map(|source| source.path.clone())
            .collect();
        plugins::Catalog::discover_with_mcp(
            self.cwd,
            self.config,
            self.sources,
            (&roots, &skip_mcp),
            settings,
            self.rules,
            self.trust_workspace,
        )
    }

    pub(crate) async fn slash_notice(
        &self,
        prompt: &str,
        rich: bool,
        has_history: bool,
        typed_git_install: bool,
    ) -> Option<String> {
        if let Some(argument) = tui::theme::command(prompt) {
            let Some(themes) = self.themes else {
                return Some("Theme selection is unavailable in this session.".into());
            };
            return Some(if argument.is_empty() {
                themes
                    .choose(rich)
                    .unwrap_or_else(|error| Some(tui::safe_text(&error.to_string())))
                    .unwrap_or_default()
            } else {
                themes.select(argument)
            });
        }
        let report = match plugins::SessionCommand::parse(prompt)? {
            plugins::SessionCommand::Browse => {
                return Some(Box::pin(self.plugin_panel(rich, has_history)).await);
            }
            plugins::SessionCommand::Validate(path) => {
                return Some(plugins::validate::session_notice(
                    path, self.cwd, self.rules,
                ));
            }
            plugins::SessionCommand::Tag(arguments) => {
                return Some(Box::pin(plugins::session_tag(arguments, self.cwd, self.rules)).await);
            }
            plugins::SessionCommand::Configure(id) => {
                let result = (|| {
                    if !io::stdin().is_terminal() || !self.sources.user {
                        return Err("Plugin configuration requires an interactive terminal with user settings enabled.".into());
                    }
                    let settings = self.load_settings()?;
                    let entry =
                        self.discover(&settings)
                            .configuration_entry(id, self.cwd, self.sources)?;
                    let plugin = self.store().configuration_plugin(&entry, &settings)?;
                    self.edit_plugin_options(&entry, &plugin, &settings, rich)
                })();
                return Some(match result {
                    Ok(true) => self.reload(false, has_history).await,
                    Ok(false) => String::new(),
                    Err(error) => tui::safe_text(&error),
                });
            }
            plugins::SessionCommand::Help => return Some(plugins::SESSION_HELP.into()),
            plugins::SessionCommand::Edit(command) => {
                return Some(
                    self.manage(command, rich, has_history, typed_git_install)
                        .await,
                );
            }
            plugins::SessionCommand::MarketplaceEdit(command) => {
                return Some(self.marketplace_edit(command, rich, has_history).await);
            }
            plugins::SessionCommand::List(filter) => self.load_settings().map(|settings| {
                self.discover(&settings).session_list(
                    self.cwd,
                    self.sources,
                    &self.applied_enablement.lock().expect("plugin enablement"),
                    filter,
                )
            }),
            plugins::SessionCommand::Marketplaces => {
                plugins::session_marketplaces(self.cwd, self.config, self.sources, self.rules)
            }
        };
        Some(
            report
                .unwrap_or_else(|error| format!("Cannot list plugins: {}", tui::safe_text(&error))),
        )
    }

    pub(crate) fn store(&self) -> plugins::Store<'_> {
        plugins::Store::new(self.cwd, self.config, self.sources, self.rules)
    }

    async fn plugin_panel(&self, rich: bool, has_history: bool) -> String {
        if !io::stdin().is_terminal() {
            return "The plugin menu requires an interactive terminal.".into();
        }
        let mut tab = PluginTab::Discover;
        let mut lists = PluginTab::ALL.map(|tab| PluginList {
            tab: Some(tab),
            ..PluginList::default()
        });
        lists[PluginTab::Installed as usize].controls.can_toggle = true;
        lists[PluginTab::Installed as usize].controls.can_favorite =
            self.sources.user && self.config.is_some();
        let mut changed = false;
        let result = loop {
            let list = &mut lists[tab as usize];
            let result = match tab {
                PluginTab::Discover => self.discover_menu(list, rich, &mut changed).await,
                PluginTab::Installed => self.installed_menu(None, rich, &mut changed, list).await,
                PluginTab::Marketplaces => {
                    self.marketplaces_menu(None, rich, &mut changed, list).await
                }
                PluginTab::Errors => self.plugin_errors(list, rich),
            };
            if let Some(tui::PluginShortcut::SwitchTab(direction, selected)) =
                list.controls.shortcut.take()
            {
                if let Some(selected) = selected {
                    list.selected = selected;
                }
                tab = tab.advance(direction);
            } else {
                break result;
            }
        };
        let error = result
            .err()
            .map(|error| tui::safe_text(&error))
            .unwrap_or_default();
        if changed {
            if !error.is_empty() {
                println!("{error}");
            }
            self.reload(false, has_history).await
        } else {
            error
        }
    }

    async fn discover_menu(
        &self,
        list: &mut PluginList,
        rich: bool,
        changed: &mut bool,
    ) -> Result<(), String> {
        let mut failure = None;
        loop {
            let settings = self.load_settings()?;
            let offers = match self
                .store()
                .offers_for_install(None, &settings, self.trust_workspace)
                .await
            {
                Ok(offers) => offers,
                Err(error) => {
                    list.select(("Available plugins", Some(&error)), &[], false, rich)?;
                    return Ok(());
                }
            };
            let labels: Vec<_> = offers
                .iter()
                .map(|offer| {
                    let description = match (&offer.suggested_topic, &offer.description) {
                        (Some(topic), Some(desc)) => {
                            Some(format!("Suggested for {topic} · {desc}"))
                        }
                        (Some(topic), None) => Some(format!("Suggested for {topic}")),
                        (None, Some(desc)) => Some(desc.clone()),
                        (None, None) => None,
                    };
                    (offer.id.as_str(), description)
                })
                .collect();
            let options: Vec<_> = labels
                .iter()
                .map(|(id, desc)| (*id, desc.as_deref()))
                .collect();
            let status = failure.take().or_else(|| {
                offers
                    .is_empty()
                    .then(|| "No plugins available from your configured marketplaces.".into())
            });
            let Some(index) = list.select(
                ("Available plugins", status.as_deref()),
                &options,
                true,
                rich,
            )?
            else {
                return Ok(());
            };
            match self
                .review_plugin_install(&offers[index], &settings, rich)
                .await
            {
                Ok(installed) => *changed |= installed,
                Err(error) => failure = Some(error),
            }
        }
    }

    fn plugin_errors(&self, list: &mut PluginList, rich: bool) -> Result<(), String> {
        let settings = self.load_settings()?;
        let errors: Vec<_> = self
            .discover(&settings)
            .errors
            .into_iter()
            .map(|error| tui::safe_text(&tui::strip_terminal_escapes(&error)))
            .collect();
        let options: Vec<_> = errors
            .iter()
            .map(|error| (error.lines().next().unwrap_or_default(), None))
            .collect();
        let status = errors.is_empty().then_some("No plugin errors.");
        while let Some(index) = list.select(("Plugin errors", status), &options, false, rich)? {
            plugin_menu_with_details("Plugin error", Some(&errors[index]), &["Back"], 0, rich)
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}
