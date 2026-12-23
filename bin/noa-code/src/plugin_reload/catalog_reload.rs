use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::plugin_reload::{PluginApplyError, PluginReload, SDK_PLUGIN_SIDELOAD_DISABLED};
use crate::settings::managed::Customization;
use crate::{lsp, mcp, plugins, print_input, print_output, settings, tui};

impl PluginReload<'_> {
    pub(crate) async fn notice(&self, prompt: &str, has_history: bool) -> Option<String> {
        let force = match tui::reload_plugins_command(prompt)? {
            "" => false,
            "--force" | "force" => true,
            _ => return Some("Usage: /reload-plugins [--force]".into()),
        };
        Some(self.reload(force, has_history).await)
    }

    pub(crate) async fn reload(&self, force: bool, has_history: bool) -> String {
        self.install.finish(false).await;
        let sources = self.sdk_sources.lock().expect("SDK plugin sources").clone();
        match self.load_settings() {
            Ok(settings) => self
                .reconcile_reload(
                    settings,
                    (&sources, false),
                    (
                        self.mcp,
                        mcp::PluginReloadMode::replace(has_history && !force),
                    ),
                )
                .await
                .unwrap_or_else(|error| error.message),
            Err(error) => format!("Cannot reload plugins: {}", tui::safe_text(&error)),
        }
    }

    pub(crate) async fn sdk_reload(
        &self,
        request: print_input::PluginReloadRequest,
        has_history: bool,
        mcp: &mcp::Connections,
    ) -> Result<Value, String> {
        self.install.finish(false).await;
        let settings = self.load_settings()?;
        let adds_plugins = !request.add.is_empty();
        if adds_plugins && settings.managed_plugins.sideload_flags_disabled() {
            return Err(SDK_PLUGIN_SIDELOAD_DISABLED.into());
        }
        let mut sources = self.sdk_sources.lock().expect("SDK plugin sources").clone();
        let path_key = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let mut known: std::collections::BTreeSet<_> = self
            .roots
            .iter()
            .map(|path| path_key(path))
            .chain(sources.iter().map(|source| path_key(&source.path)))
            .collect();
        sources.extend(
            request
                .add
                .into_iter()
                .filter(|source| known.insert(path_key(&source.path))),
        );
        let result = self
            .reconcile_reload(
                settings,
                (&sources, adds_plugins),
                (
                    self.background_mcp,
                    mcp::PluginReloadMode::replace(request.hold_on_cache_impact && has_history),
                ),
            )
            .await;
        let impact = match result {
            Ok(_) => {
                *self.sdk_sources.lock().expect("SDK plugin sources") = sources;
                None
            }
            Err(PluginApplyError {
                cache_impact: Some(impact),
                ..
            }) => Some(impact),
            Err(error) => return Err(error.message),
        };
        let commands = print_output::sdk_commands(
            self.slash_commands,
            self.advisor_enabled,
            print_output::sdk_skill_commands(self.files),
            mcp,
        );
        let agents = self.agents.sdk_agents();
        let inventory = self.sdk_inventory.lock().expect("SDK plugin inventory");
        let mut response = json!({"commands":commands,"agents":agents,"plugins":inventory.0,
            "mcpServers":mcp.status()["mcpServers"],"error_count":inventory.1});
        if request.hold_on_cache_impact {
            response["held"] = json!(impact.is_some());
        }
        if let Some(impact) = impact {
            response["cache_impact"] = json!({"mcp_servers_added":impact.added,
                "mcp_servers_removed":impact.removed,"lsp_tool_change":impact.lsp_tool_change});
        }
        Ok(response)
    }

    pub(crate) async fn reload_after_registration(&self) {
        self.install.finish(false).await;
        let sources = self.sdk_sources.lock().expect("SDK plugin sources").clone();
        let result = match self.load_settings() {
            Ok(settings) => self
                .reconcile_reload(
                    settings,
                    (&sources, false),
                    (self.background_mcp, mcp::PluginReloadMode::Register),
                )
                .await
                .map_err(|error| error.message),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            eprintln!(
                "Cannot reload plugins after registering directory: {}",
                tui::safe_text(&error)
            );
        }
    }

    async fn reconcile_reload(
        &self,
        mut settings: settings::Settings,
        (sources, adds_plugins): (&[print_input::PluginSource], bool),
        activation: (Option<&mcp::Connections>, mcp::PluginReloadMode),
    ) -> Result<String, PluginApplyError> {
        self.background.discard_plugin_notices();
        if !self.mode.bare && !self.mode.safe {
            let renames = Box::pin(
                self.store()
                    .with_managed(&settings.managed_plugins)
                    .migrate_renames(&settings, self.trust_workspace),
            )
            .await;
            renames.print();
            if renames.changed {
                settings = self.load_settings().map_err(|message| PluginApplyError {
                    message,
                    cache_impact: None,
                })?;
            }
        }
        let provision_errors = if self.mode.bare || self.mode.safe {
            Default::default()
        } else {
            let mut report = plugins::Catalog::reconcile_managed_plugins(
                self.cwd,
                self.config,
                self.sources,
                &settings,
                self.rules,
            )
            .await;
            match plugins::Store::new(self.cwd, self.config, self.sources, self.rules)
                .refresh_command_plugins(&settings, self.trust_workspace, true)
                .await
            {
                Ok(refreshed) => report.errors.extend(refreshed.errors),
                Err(error) => report.errors.push(error),
            }
            report
        };
        let mut catalog = self.discover_with_sources(&settings, sources);
        let dependency_reload = catalog
            .reconcile_dependencies(
                self.cwd,
                self.config,
                self.sources,
                &settings,
                self.rules,
                self.trust_workspace,
            )
            .await;
        let dependencies = dependency_reload.summary();
        if !dependencies.is_empty() {
            settings = self.load_settings().map_err(|error| PluginApplyError {
                message: format!(
                    "Cannot reload plugins: {}{dependencies} installed but not applied.",
                    tui::safe_text(&error),
                ),
                cache_impact: None,
            })?;
            if adds_plugins && settings.managed_plugins.sideload_flags_disabled() {
                return Err(PluginApplyError {
                    message: SDK_PLUGIN_SIDELOAD_DISABLED.into(),
                    cache_impact: None,
                });
            }
            catalog = self.discover_with_sources(&settings, sources);
        }
        let mut errors = provision_errors.errors;
        errors.extend(dependency_reload.errors);
        self.apply_catalog(&settings, catalog, errors, &dependencies, activation)
            .await
    }

    pub(crate) async fn apply_catalog(
        &self,
        settings: &settings::Settings,
        catalog: plugins::Catalog,
        additional_errors: Vec<String>,
        dependencies: &str,
        (mcp, mut mode): (Option<&mcp::Connections>, mcp::PluginReloadMode),
    ) -> Result<String, PluginApplyError> {
        for notice in &catalog.notices {
            eprintln!("{}", tui::safe_text(notice));
        }
        let enablement = catalog.session_enablement(self.cwd, self.sources);
        let sdk_plugins = catalog.sdk_plugins();
        let plugins = catalog.active;
        let mut errors = catalog.errors;
        errors.extend(additional_errors);
        let error_count = errors.len();
        let deferred = |warning: String| {
            if dependencies.is_empty() {
                warning
            } else {
                format!("{warning}\n{dependencies} installed but not applied.")
            }
        };
        let activation = if self.slash_commands {
            "Run /reload-plugins --force to apply."
        } else {
            "Start a new session to apply."
        };
        if let mcp::PluginReloadMode::Replace(Some(impact)) = &mut mode
            && self.lsp_tool_enabled
            && self.rules.permits_tool(lsp::NAME)
            && self.rules.permits_tool("read")
        {
            let active = self.language_servers.available();
            let pending = lsp::plugin_has_server(&plugins, self.cwd);
            if active != pending {
                impact.lsp_tool_change = Some(if pending { "adds" } else { "removes" });
            }
        }
        let held = |impact: mcp::PluginCacheImpact| {
            let warning = if impact.lsp_tool_change.is_some() {
                format!("This reload changes the LSP tool. {activation}")
            } else if self.slash_commands && self.mcp.is_some() {
                impact.notice()
            } else {
                "This reload changes MCP tools and can invalidate the prompt cache. Start a new session to apply.".into()
            };
            PluginApplyError {
                message: deferred(warning),
                cache_impact: Some(impact),
            }
        };
        let hooks_disabled =
            self.directories.hooks_disabled() || settings.directories.hooks_disabled();
        let active_hooks = if hooks_disabled {
            &[]
        } else {
            plugins.as_slice()
        };
        let hooks = active_hooks
            .iter()
            .flat_map(|plugin| plugin.hooks().values())
            .filter_map(Value::as_array)
            .flatten()
            .filter_map(|group| group["hooks"].as_array())
            .flatten()
            .filter(|hook| {
                matches!(
                    hook["type"].as_str(),
                    Some("command" | "http" | "mcp_tool" | "prompt" | "agent")
                )
            })
            .count();
        if hooks != 0
            && let Err(error) = self.directories.ensure_hook_session()
        {
            return Err(PluginApplyError {
                message: deferred(format!("Cannot prepare plugin hooks: {error}")),
                cache_impact: None,
            });
        }
        let servers = if let Some(mcp) = mcp {
            match mcp
                .reload_plugins(&plugins, self.cwd, &settings.mcp, mode)
                .await
            {
                Ok((servers, failures)) => {
                    errors.extend(
                        failures
                            .into_iter()
                            .map(|(name, error)| format!("{name}: {error}")),
                    );
                    format!(" · {servers} plugin MCP servers")
                }
                Err(impact) => return Err(held(impact)),
            }
        } else {
            if let mcp::PluginReloadMode::Replace(Some(impact)) = mode
                && impact.lsp_tool_change.is_some()
            {
                return Err(held(impact));
            }
            String::new()
        };
        if self
            .directories
            .set_plugin_hooks(active_hooks, noa_code_tools::project_root(self.cwd))
        {
            self.directories.refresh_hook_watches(
                self.directories
                    .shell_directory()
                    .as_deref()
                    .unwrap_or(self.cwd),
            );
        }
        let plugins: Arc<[noa_code_tools::LocalPlugin]> = plugins.into();
        let skills = if self.skills_enabled {
            self.files.replace_plugins(
                plugins.clone(),
                settings
                    .managed_plugins
                    .adopted_skill_sources(self.sources, self.trust_workspace),
                settings.managed_plugins.locks(Customization::Skills),
            )
        } else {
            0
        };
        let agents = self.agents.replace_plugins(&plugins).len();
        self.rules.shell_environment().set_plugin_bins(&plugins);
        self.styles.reload_plugins(&plugins);
        if let Some(themes) = self.themes {
            themes.reload_plugins(&plugins);
        }
        let (language_servers, failures) = self
            .language_servers
            .replace_plugins(&plugins, self.cwd)
            .await;
        *self.applied_enablement.lock().expect("plugin enablement") = enablement;
        *self.sdk_inventory.lock().expect("SDK plugin inventory") = (sdk_plugins, error_count);
        errors.extend(failures);
        let language_servers = if language_servers == 0 {
            String::new()
        } else {
            format!(" · {language_servers} language servers")
        };
        if let Some(monitors) = &self.monitors {
            Box::pin(monitors.replace(&plugins)).await;
        }
        let mut report = format!(
            "Reloaded: {} plugins · {skills} skills · {agents} agents · {hooks} hooks{servers}{language_servers}",
            plugins.len()
        );
        if !dependencies.is_empty() {
            report.push_str(&format!("{dependencies} resolved"));
        }
        if !errors.is_empty() {
            report.push_str(&format!(" · {} errors during load.", errors.len()));
            for error in errors {
                report.push('\n');
                report.push_str(&tui::safe_text(&error));
            }
        }
        Ok(report)
    }
}
