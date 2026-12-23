use std::io;
use std::sync::Arc;

use serde_json::Value;

use crate::approval_dialog::plugin_option_reply;
use crate::plugin_reload::{PluginReload, PluginSetting, plugin_menu};
use crate::{config_controls, plugins, settings, tui};

impl PluginReload<'_> {
    pub(crate) async fn show_config(
        &self,
        controls: &mut config_controls::Controls<'_>,
        argument: &str,
        (rich, has_history): (bool, bool),
        model: (&str, Option<&'static str>),
        configure_model: impl AsyncFnMut(Option<&str>) -> String,
    ) -> io::Result<()> {
        let rows = if argument.is_empty() && self.sources.user && self.config.is_some() {
            match self.load_settings() {
                Ok(settings) => self.config_plugin_rows(&settings),
                Err(error) => {
                    eprintln!("Cannot load plugin settings: {}", tui::safe_text(&error));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let labels: Vec<_> = rows.iter().map(|row| row.label.as_str()).collect();
        if let Some(index) = controls
            .show(argument, rich, model, &labels, configure_model)
            .await?
        {
            match self.edit_config_plugin_row(&rows[index], rich) {
                Ok(true) => println!("{}", self.reload(false, has_history).await),
                Ok(false) => (),
                Err(error) => eprintln!("{}", tui::safe_text(&error)),
            }
        }
        Ok(())
    }

    fn config_plugin_rows(&self, settings: &settings::Settings) -> Vec<PluginSetting> {
        let catalog = self.discover(settings);
        let store = self.store();
        let mut rows = Vec::new();
        for entry in catalog
            .installed_for_session(self.cwd, self.sources)
            .into_iter()
            .filter(|entry| entry.enabled)
        {
            let Ok(plugin) = store.configuration_plugin(&entry, settings) else {
                continue;
            };
            let entry = Arc::new(entry);
            let Ok(managed) = store.managed_plugin_options(&entry.id, settings) else {
                continue;
            };
            for (key, field) in plugin.user_config_fields() {
                if field["sensitive"] == true || field["multiple"] == true {
                    continue;
                }
                let title = field["title"].as_str().expect("validated option title");
                let value = plugin
                    .user_config_values()
                    .get(key)
                    .map(Value::to_string)
                    .unwrap_or_else(|| "Not set".into());
                let policy = if managed
                    .as_ref()
                    .is_some_and(|values| values.contains_key(key))
                {
                    " · Managed"
                } else {
                    ""
                };
                rows.push(PluginSetting {
                    entry: entry.clone(),
                    key: key.to_owned(),
                    field: field.clone(),
                    label: format!(
                        "{} · {}  {}{policy}",
                        tui::safe_text(&entry.id),
                        tui::safe_text(title),
                        tui::safe_text(&value)
                    ),
                });
            }
        }
        rows
    }

    fn edit_config_plugin_row(&self, row: &PluginSetting, rich: bool) -> Result<bool, String> {
        let settings = self.load_settings()?;
        if self
            .store()
            .managed_plugin_options(&row.entry.id, &settings)?
            .is_some_and(|values| values.contains_key(&row.key))
        {
            return Err("Set by managed settings.".into());
        }
        let Some(value) = plugin_option_reply(&row.field, rich)? else {
            return Ok(false);
        };
        self.store().save_plugin_options(
            &row.entry,
            serde_json::Map::from_iter([(row.key.clone(), value)]),
            &self.load_settings()?,
        )
    }

    pub(crate) fn edit_plugin_options(
        &self,
        entry: &plugins::InstalledPlugin,
        plugin: &noa_code_tools::LocalPlugin,
        settings: &settings::Settings,
        rich: bool,
    ) -> Result<bool, String> {
        let id = &entry.id;
        let managed = self.store().managed_plugin_options(id, settings)?;
        let fields: Vec<_> = plugin
            .user_config_fields()
            .iter()
            .filter(|(key, field)| {
                field["sensitive"] != true
                    && !managed
                        .as_ref()
                        .is_some_and(|options| options.contains_key(*key))
            })
            .collect();
        if fields.is_empty() {
            return Err("There are no editable public options for this plugin.".into());
        }
        let mut changes = serde_json::Map::new();
        let mut selected = 0;
        let mut error = None;
        loop {
            let labels: Vec<_> = fields
                .iter()
                .map(|(key, field)| {
                    let title = field["title"].as_str().expect("validated option title");
                    let value = changes
                        .get(*key)
                        .or_else(|| plugin.user_config_values().get(*key))
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "Not set".into());
                    format!("{} · {}", tui::safe_text(title), tui::safe_text(&value))
                })
                .collect();
            let mut actions: Vec<_> = labels.iter().map(String::as_str).collect();
            actions.extend(["Save options", "Cancel"]);
            let title = error
                .take()
                .unwrap_or_else(|| format!("Options for {}", tui::safe_text(id)));
            let Some(index) =
                plugin_menu(&title, &actions, selected, rich).map_err(|error| error.to_string())?
            else {
                return Ok(false);
            };
            if index == fields.len() {
                if let Some((_, field)) = fields.iter().find(|(key, field)| {
                    field["required"] == true
                        && !changes.contains_key(*key)
                        && !plugin.user_config_values().contains_key(*key)
                }) {
                    let title = field["title"].as_str().expect("validated option title");
                    error = Some(format!("Set {} before saving.", tui::safe_text(title)));
                    continue;
                }
                return self
                    .store()
                    .save_plugin_options(entry, changes, &self.load_settings()?);
            }
            let Some((key, field)) = fields.get(index) else {
                return Ok(false);
            };
            selected = index;
            let result = plugin_option_reply(field, rich).and_then(|value| {
                if let Some(value) = &value {
                    plugin
                        .validate_public_option(key, value)
                        .map_err(str::to_owned)?;
                }
                Ok(value)
            });
            match result {
                Ok(Some(value)) => {
                    changes.insert((*key).clone(), value);
                }
                Ok(None) => {}
                Err(message) => error = Some(tui::safe_text(&message)),
            }
        }
    }
}
