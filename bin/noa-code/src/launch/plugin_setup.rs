use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::plugin_reload::PluginInstall;
use crate::run_exit::fail;
use crate::{background_tasks, mods, plugins, settings, tui};

pub(super) struct PluginSetup {
    pub(super) plugins: Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) plugin_error_count: usize,
    pub(super) plugin_enablement: BTreeMap<String, bool>,
    pub(super) sdk_plugins: Vec<serde_json::Value>,
}

pub(super) struct PluginContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) cwd: &'a PathBuf,
    pub(super) settings: &'a settings::Settings,
    pub(super) plugin_dirs: &'a [PathBuf],
    pub(super) plugin_install: &'a PluginInstall,
    pub(super) background: &'a background_tasks::Tasks,
}

pub(super) async fn load_plugins(context: PluginContext<'_>) -> Result<PluginSetup, ExitCode> {
    let PluginContext {
        options,
        cli,
        cwd,
        settings,
        plugin_dirs,
        plugin_install,
        background,
    } = context;
    let LaunchOptions {
        explorer,
        bare,
        safe_mode,
        ref claude_config,
        instruction_sources,
        trust_project_instructions,
        interactive,
        print,
        ..
    } = *options;
    let permission_rules = &settings.permissions;
    let requested_plugin_install = !explorer
        && !bare
        && !safe_mode
        && plugins::Catalog::has_managed_plugin_declarations(settings);
    let synchronous_plugin_install = settings.sync_plugin_install();
    let (plugins, plugin_errors, plugin_enablement, sdk_plugins) = if explorer {
        (Vec::new(), Vec::new(), BTreeMap::new(), Vec::new())
    } else {
        let mut errors = if requested_plugin_install && synchronous_plugin_install {
            plugins::Catalog::reconcile_managed_plugins_synchronously(
                cwd,
                claude_config.as_deref(),
                instruction_sources,
                settings,
                permission_rules,
            )
            .await
            .errors
        } else {
            Vec::new()
        };
        if !bare && !safe_mode {
            match plugins::Store::new(
                cwd,
                claude_config.as_deref(),
                instruction_sources,
                permission_rules,
            )
            .refresh_command_plugins(settings, trust_project_instructions, true)
            .await
            {
                Ok(refreshed) => errors.extend(refreshed.errors),
                Err(error) => errors.push(error),
            }
        }
        let catalog = plugins::Catalog::discover(
            cwd,
            claude_config.as_deref(),
            instruction_sources,
            plugin_dirs,
            settings,
            permission_rules,
            trust_project_instructions,
        );
        let enablement = catalog.session_enablement(cwd, instruction_sources);
        let sdk_plugins = catalog.sdk_plugins();
        for notice in &catalog.notices {
            eprintln!("{}", tui::safe_text(notice));
        }
        errors.extend(catalog.errors);
        (catalog.active, errors, enablement, sdk_plugins)
    };
    let plugin_error_count = plugin_errors.len();
    for error in plugin_errors {
        eprintln!("Cannot load local plugin: {}", tui::safe_text(&error));
    }
    if requested_plugin_install && !synchronous_plugin_install {
        let cwd = cwd.clone();
        let config = claude_config.clone();
        let settings = settings.clone();
        let background = background.clone();
        let progress = background.begin_plugin_install();
        plugin_install
            .start(async move {
                let report = plugins::Catalog::reconcile_managed_plugins(
                    &cwd,
                    config.as_deref(),
                    instruction_sources,
                    &settings,
                    &settings.permissions,
                )
                .await;
                if interactive && !print {
                    for error in report.errors {
                        background.report_plugin_notice(error);
                    }
                } else {
                    for error in report.errors {
                        eprintln!(
                            "Cannot apply managed plugin configuration: {}",
                            tui::safe_text(&error)
                        );
                    }
                }
                progress.complete(report.changed);
            })
            .await;
    }
    let project = noa_code_tools::project_root(cwd);
    let (mods, mod_errors) = mods::Mods::start(&plugins, settings);
    for error in mod_errors {
        eprintln!("Cannot load mod: {}", tui::safe_text(&error));
    }
    settings.directories.set_mods(mods);
    if cli.eval_hook_plugins.is_empty() {
        settings.directories.set_plugin_hooks(&plugins, project);
    } else {
        if settings.managed_plugins.sideload_flags_disabled() {
            return Err(fail(
                "Eval plugin hooks blocked by managed disableSideloadFlags",
            ));
        }
        let (roots, _) = cli.eval_hook_plugins.as_chunks::<2>();
        let mut evaluated = Vec::with_capacity(roots.len());
        for [snapshot, root] in roots {
            let snapshot = snapshot.canonicalize().ok();
            let Some(active) = plugins
                .iter()
                .find(|plugin| Some(plugin.root()) == snapshot.as_deref())
            else {
                continue;
            };
            match noa_code_tools::LocalPlugin::load_installed_hooks(
                root,
                active.name(),
                permission_rules,
            ) {
                Ok(plugin) if plugin.name() == active.name() => evaluated.push(plugin),
                Ok(_) => eprintln!(
                    "Cannot load eval plugin hooks from {}: the plugin name changed",
                    tui::safe_text(&root.to_string_lossy())
                ),
                Err(error) => eprintln!(
                    "Cannot load eval plugin hooks from {}: {}",
                    tui::safe_text(&root.to_string_lossy()),
                    tui::safe_text(&error.to_string()),
                ),
            }
        }
        settings
            .directories
            .set_eval_plugin_hooks(&plugins, &evaluated, cwd);
    }
    permission_rules
        .shell_environment()
        .set_plugin_bins(&plugins);
    let plugins: Arc<[noa_code_tools::LocalPlugin]> = plugins.into();
    Ok(PluginSetup {
        plugins,
        plugin_error_count,
        plugin_enablement,
        sdk_plugins,
    })
}
