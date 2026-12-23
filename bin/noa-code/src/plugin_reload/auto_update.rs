use std::path::Path;

use noa_code_core::StopReason;
use serde_json::Value;

use crate::plugin_reload::PluginReload;
use crate::{mcp, plugins, settings, tui};

impl PluginReload<'_> {
    pub(crate) fn sdk_settings(&self) -> settings::sdk::Sources<'_> {
        settings::sdk::Sources {
            cwd: self.cwd,
            config: self.config,
            selected: self.sources,
            flag_settings: self.sdk_flag_settings,
            managed: self.managed_plugins,
            rules: self.rules,
        }
    }

    pub(crate) fn update_sdk_settings(
        &self,
        request: &Value,
        applied: Option<&settings::sdk::AppliedModel>,
    ) -> Result<(), settings::sdk::UpdateError> {
        match settings::sdk::Update::parse(request, self.sources)? {
            settings::sdk::Update::LocalStyle(style) => {
                let override_style = self.sdk_settings().output_style_override()?;
                self.styles.update_sdk_style(style, override_style)?;
            }
            settings::sdk::Update::UserEffort(effort) if effort != "max" => {
                let model =
                    applied.ok_or_else(|| "update_settings: no current model".to_owned())?;
                let config = self
                    .config
                    .ok_or_else(|| "update_settings: no user settings directory".to_owned())?;
                settings::Settings::save_model_choice(
                    self.directories,
                    config,
                    None,
                    Some((&model.model, &effort)),
                )
                .map_err(|error| format!("update_settings: {error}"))?;
            }
            settings::sdk::Update::UserEffort(_) => {}
        }
        Ok(())
    }

    pub(crate) fn schedule_auto_update(
        &self,
        jobs: &mut tokio::task::JoinSet<()>,
        delay: std::time::Duration,
    ) {
        if self.mode.bare || self.mode.safe || self.mode.restricted {
            return;
        }
        let cwd = self.cwd.to_owned();
        let config = self.config.map(Path::to_owned);
        let managed_plugins = self.managed_plugins.clone();
        let explicit = self.explicit.map(std::ffi::OsStr::to_owned);
        let rules = self.rules.clone();
        let sources = self.sources;
        let trust_workspace = self.trust_workspace;
        let slash_commands = self.slash_commands;
        let background = self.background.clone();
        let progress = background.begin_plugin_update();
        jobs.spawn(async move {
            let _progress = progress;
            tokio::time::sleep(delay).await;
            let result = async {
                let explicit = explicit
                    .as_deref()
                    .map(settings::read_override)
                    .transpose()?;
                let policy = managed_plugins
                    .reload()
                    .map_err(|error| format!("Cannot read managed settings: {error}"))?;
                let settings = settings::Settings::load_with_policy(
                    &cwd,
                    config.as_deref(),
                    sources,
                    explicit,
                    policy,
                )?;
                plugins::Store::new(&cwd, config.as_deref(), sources, &rules)
                    .auto_update_plugins(&settings, trust_workspace)
                    .await
            }
            .await;
            match result {
                Ok(report) => {
                    let apply = if slash_commands {
                        "Run /reload-plugins to apply"
                    } else {
                        "Start a new session to apply"
                    };
                    for id in report.updated {
                        let name = id.split_once('@').expect("marketplace plugin ID").0;
                        background
                            .report_plugin_notice(format!("Plugin updated: {name} · {apply}"));
                    }
                    for notice in report.notices {
                        background.report_plugin_notice(format!("{notice} · {apply}"));
                    }
                    for error in report.errors {
                        background.report_plugin_notice(format!("Plugin auto-update: {error}"));
                    }
                }
                Err(error) => {
                    background.report_plugin_notice(format!("Plugin auto-update: {error}"))
                }
            }
        });
    }

    pub(crate) fn schedule_command_plugin_refresh(&self, jobs: &mut tokio::task::JoinSet<()>) {
        if self.mode.bare || self.mode.safe || self.mode.restricted {
            return;
        }
        let cwd = self.cwd.to_owned();
        let config = self.config.map(Path::to_owned);
        let managed_plugins = self.managed_plugins.clone();
        let explicit = self.explicit.map(std::ffi::OsStr::to_owned);
        let rules = self.rules.clone();
        let sources = self.sources;
        let trust_workspace = self.trust_workspace;
        let background = self.background.clone();
        let progress = background.begin_plugin_update();
        jobs.spawn(async move {
            let _progress = progress;
            let result = async {
                let explicit = explicit
                    .as_deref()
                    .map(settings::read_override)
                    .transpose()?;
                let policy = managed_plugins
                    .reload()
                    .map_err(|error| format!("Cannot read managed settings: {error}"))?;
                let settings = settings::Settings::load_with_policy(
                    &cwd,
                    config.as_deref(),
                    sources,
                    explicit,
                    policy,
                )?;
                plugins::Store::new(&cwd, config.as_deref(), sources, &rules)
                    .refresh_command_plugins(&settings, trust_workspace, false)
                    .await
            }
            .await;
            match result {
                Ok(report) => {
                    if !report.updated.is_empty() {
                        background.begin_plugin_install().complete(true);
                    }
                    for error in report.errors {
                        background.report_plugin_notice(format!("Command plugin refresh: {error}"));
                    }
                }
                Err(error) => {
                    background.report_plugin_notice(format!("Command plugin refresh: {error}"));
                }
            }
        });
    }

    fn background_refresh_allowed(&self) -> bool {
        self.interactive
            || self
                .load_settings()
                .is_ok_and(|settings| settings.background_plugin_refresh_enabled())
    }

    pub(crate) async fn activate_pending(
        &self,
        stop: Option<&StopReason>,
        has_history: bool,
    ) -> bool {
        let safe = match stop {
            None => !has_history,
            Some(StopReason::EndTurn | StopReason::MaxTokens | StopReason::Refusal(_)) => true,
            _ => false,
        };
        if !safe
            || !self.background_refresh_allowed()
            || !self.background.take_plugin_install_ready()
        {
            return false;
        }
        let report = match self.load_settings() {
            Ok(settings) => {
                let catalog = self.discover(&settings);
                self.apply_catalog(
                    &settings,
                    catalog,
                    Vec::new(),
                    "",
                    (
                        self.background_mcp,
                        mcp::PluginReloadMode::replace(has_history),
                    ),
                )
                .await
                .unwrap_or_else(|error| error.message)
            }
            Err(error) => format!("Cannot reload plugins: {}", tui::safe_text(&error)),
        };
        self.background.report_plugin_notice(report);
        true
    }
}
