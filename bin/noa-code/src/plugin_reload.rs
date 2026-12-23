use std::collections::BTreeMap;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use noa_code_agent::InstructionSources;
use noa_code_tools::{PermissionMode, ProtectedPaths};
use serde_json::Value;

use crate::approval_dialog::terminal_reply;
use crate::runtime::Terminal;
use crate::settings::DirectorySettings;
use crate::{
    agent_profiles, background_tasks, lsp, mcp, output_styles, plugins, print_input, sessions,
    settings, shell_mode, tui,
};

mod auto_update;
mod catalog_reload;
mod config_rows;
mod doctor_report;
mod install;
mod installed;
mod marketplaces;
mod panel;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
enum PluginTab {
    Discover,
    Installed,
    Marketplaces,
    Errors,
}

impl PluginTab {
    const ALL: [Self; 4] = [
        Self::Discover,
        Self::Installed,
        Self::Marketplaces,
        Self::Errors,
    ];
    const LABELS: [&str; 4] = ["Discover", "Installed", "Marketplaces", "Errors"];

    fn advance(self, direction: tui::TabDirection) -> Self {
        let count = Self::ALL.len();
        let step = match direction {
            tui::TabDirection::Next => 1,
            tui::TabDirection::Previous => count - 1,
        };
        Self::ALL[(self as usize + step) % count]
    }

    fn heading(self, title: &str, rich: bool) -> String {
        let tabs = Self::LABELS
            .iter()
            .enumerate()
            .map(|(index, label)| {
                if index == self as usize {
                    format!("[{label}]")
                } else {
                    (*label).to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" · ");
        if rich && !tui::screen_reader::enabled() {
            format!("{tabs}\nTab / Shift+Tab switch panels\n{title}")
        } else {
            format!("{tabs}\n{title}")
        }
    }
}

#[derive(Default)]
pub(crate) struct PluginList {
    tab: Option<PluginTab>,
    selected: usize,
    filter: String,
    controls: tui::PluginTabControls,
}

impl PluginList {
    fn select(
        &mut self,
        heading: (&str, Option<&str>),
        items: &[(&str, Option<&str>)],
        searchable: bool,
        rich: bool,
    ) -> Result<Option<usize>, String> {
        let selected = self.selected.min(items.len().saturating_sub(1));
        let choice = if let Some(tab) = self.tab {
            let title = tab.heading(heading.0, rich);
            let query = (searchable && !items.is_empty()).then_some(&mut self.filter);
            tui::select_plugin_tab(
                (&title, heading.1),
                items,
                selected,
                query,
                &mut self.controls,
                rich,
            )
        } else if searchable {
            tui::select_searchable_menu_item(heading.0, items, selected, &mut self.filter, rich)
        } else {
            let labels: Vec<_> = items.iter().map(|(label, _)| *label).collect();
            plugin_menu_with_details(heading.0, heading.1, &labels, selected, rich)
        }
        .map_err(|error| error.to_string())?;
        if let Some(index) = choice {
            self.selected = index;
        }
        Ok(choice)
    }
}

pub(crate) struct PluginReload<'a> {
    pub(crate) cwd: &'a Path,
    pub(crate) managed_plugins: &'a settings::managed::PluginPolicy,
    pub(crate) marketplace_removals: &'a [String],
    pub(crate) install: &'a PluginInstall,
    pub(crate) background: &'a background_tasks::Tasks,
    pub(crate) roots: &'a [PathBuf],
    pub(crate) archives: &'a [plugins::archives::Archive],
    pub(crate) config: Option<&'a Path>,
    pub(crate) sources: InstructionSources,
    pub(crate) explicit: Option<&'a std::ffi::OsStr>,
    pub(crate) sdk_flag_settings: Option<&'a serde_json::Map<String, Value>>,
    pub(crate) directories: &'a DirectorySettings,
    pub(crate) rules: &'a noa_code_tools::PermissionRules,
    pub(crate) permissions: PermissionMode,
    pub(crate) protected: &'a ProtectedPaths,
    pub(crate) files: &'a noa_code_tools::ContextFiles,
    pub(crate) agents: &'a agent_profiles::Catalog,
    pub(crate) styles: &'a output_styles::Styles<'a>,
    pub(crate) themes: Option<&'a tui::theme::Themes<'a>>,
    pub(crate) monitors: Option<Arc<shell_mode::PluginMonitors>>,
    pub(crate) language_servers: &'a lsp::Servers,
    pub(crate) lsp_tool_enabled: bool,
    pub(crate) skills_enabled: bool,
    pub(crate) skill_listing_enabled: bool,
    pub(crate) slash_commands: bool,
    pub(crate) advisor_enabled: bool,
    pub(crate) doctor_enabled: bool,
    pub(crate) doctor_prompt_audit_enabled: bool,
    pub(crate) mode: settings::LaunchMode,
    pub(crate) interactive: bool,
    pub(crate) trust_workspace: bool,
    pub(crate) mcp: Option<&'a mcp::Connections>,
    pub(crate) background_mcp: Option<&'a mcp::Connections>,
    pub(crate) applied_enablement: Mutex<BTreeMap<String, bool>>,
    pub(crate) sdk_sources: Mutex<Vec<print_input::PluginSource>>,
    pub(crate) sdk_inventory: Mutex<(Vec<Value>, usize)>,
}

pub(crate) struct PluginApplyError {
    message: String,
    cache_impact: Option<mcp::PluginCacheImpact>,
}

const SDK_PLUGIN_SIDELOAD_DISABLED: &str =
    "reload_plugins add_plugins is disabled by managed settings (disableSideloadFlags)";

struct PluginSetting {
    entry: Arc<plugins::InstalledPlugin>,
    key: String,
    field: Value,
    label: String,
}

#[derive(Default)]
pub(crate) struct PluginInstall {
    jobs: tokio::sync::Mutex<tokio::task::JoinSet<()>>,
}

impl PluginInstall {
    pub(crate) async fn start(&self, work: impl std::future::Future<Output = ()> + Send + 'static) {
        self.jobs.lock().await.spawn(work);
    }

    pub(crate) async fn finish(&self, cancel: bool) {
        let mut jobs = self.jobs.lock().await;
        if cancel {
            jobs.abort_all();
        }
        while let Some(result) = jobs.join_next().await {
            if let Err(error) = result
                && !error.is_cancelled()
            {
                eprintln!(
                    "Managed plugin installation failed: {}",
                    tui::safe_text(&error.to_string())
                );
            }
        }
    }
}

pub(crate) async fn activate_pending_plugins(
    reload: &PluginReload<'_>,
    state: &sessions::ConversationState,
    terminal: &mut Terminal,
) {
    if Box::pin(reload.activate_pending(state.history.1.as_ref(), !state.history.0.is_empty()))
        .await
    {
        terminal.emit_background_events();
    }
}

pub(crate) fn plugin_menu(
    title: &str,
    options: &[&str],
    selected: usize,
    rich: bool,
) -> io::Result<Option<usize>> {
    plugin_menu_with_details(title, None, options, selected, rich)
}

fn plugin_menu_with_details(
    title: &str,
    details: Option<&str>,
    options: &[&str],
    selected: usize,
    rich: bool,
) -> io::Result<Option<usize>> {
    if !io::stdin().is_terminal() {
        return Err(io::Error::other(
            "The plugin menu requires an interactive terminal.",
        ));
    }
    if rich || tui::screen_reader::enabled() {
        let options: Vec<_> = options.iter().map(|option| (*option, false)).collect();
        return tui::select_menu_item_with_details(title, details, &options, selected)
            .map(|choice| choice.map(|(index, _)| index));
    }
    println!("{title}");
    if let Some(details) = details {
        println!("{details}\n");
    }
    for (index, option) in options.iter().enumerate() {
        println!("  {}. {option}", index + 1);
    }
    loop {
        eprint!("Choose a plugin menu number (Enter cancels): ");
        io::stderr().flush()?;
        let Some(reply) = terminal_reply(&io::stdin(), false)? else {
            return Ok(None);
        };
        let reply = reply.trim();
        if reply.is_empty() {
            return Ok(None);
        }
        if let Some(index) = reply
            .parse::<usize>()
            .ok()
            .and_then(|index| index.checked_sub(1))
            && index < options.len()
        {
            return Ok(Some(index));
        }
        println!("Choose a number from 1 to {}.", options.len());
    }
}

pub(crate) fn run_interactive_plugin_startup(
    cwd: &Path,
    config: Option<&Path>,
    sources: InstructionSources,
    rules: &Arc<noa_code_tools::PermissionRules>,
    settings: &settings::Settings,
) {
    if settings.official_marketplace_autoinstall_disabled() {
        let cwd = cwd.to_owned();
        let config = config.map(Path::to_owned);
        let rules = rules.clone();
        let settings = settings.clone();
        tokio::spawn(async move {
            let _ = plugins::Store::new(&cwd, config.as_deref(), sources, &rules)
                .reconcile_official_marketplace_autoinstall(&settings, None)
                .await;
        });
    }
    if settings.show_tips_preference().0
        && let Ok(tips) = plugins::Store::new(cwd, config, sources, rules).plugin_suggestion_tips(
            &settings.managed_plugins,
            &[],
            &[],
        )
    {
        for tip in tips {
            eprintln!("{}", tui::safe_text(&tip));
        }
    }
}
