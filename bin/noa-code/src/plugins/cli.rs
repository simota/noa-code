use std::io;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use noa_code_agent::InstructionSources;
use serde_json::json;

use super::manage::{self, MarketplaceCommand};
use super::{
    Action, Catalog, Scope, WriteScope, configure, details, eval, failed_inline_json, skills_dir,
    tag, validate,
};
use crate::{settings::Settings, tui};

#[derive(Subcommand)]
pub enum Command {
    /// Validate a plugin, marketplace, or directory of components
    Validate(validate::Arguments),
    /// Create and run plugin evaluation cases
    Eval(Box<eval::Arguments>),
    #[command(flatten)]
    Manage(ManagementCommand),
}

#[derive(Subcommand)]
pub enum ManagementCommand {
    /// Create a plugin in the personal skills directory
    #[command(visible_alias = "new")]
    Init(skills_dir::Init),
    /// Validate the plugin and create an annotated Git release tag
    Tag(tag::Arguments),
    /// List installed and session-only plugins
    #[command(visible_alias = "ls")]
    List {
        /// Write plugin records as a JSON array
        #[arg(long)]
        json: bool,
        /// Include marketplace offers in JSON output
        #[arg(long)]
        available: bool,
        /// Include saved data sizes for all installed plugins or one plugin ID
        #[arg(long, num_args = 0..=1, value_name = "PLUGIN")]
        data_size: Option<Option<String>>,
    },
    /// Show a plugin's components and projected token cost
    Details { name: String },
    /// Show a plugin's options or update public options from standard input
    Configure {
        /// Plugin ID shown by plugin list (name@marketplace)
        plugin: String,
        #[arg(long)]
        json: bool,
        /// Read a JSON object of option names and single-line string values
        #[arg(long)]
        values_stdin: bool,
    },
    /// Install a plugin from a marketplace
    #[command(visible_alias = "i")]
    Install {
        plugin: String,
        /// Add or reuse the marketplace at this source and install from it
        #[arg(long, value_name = "SOURCE")]
        marketplace: Option<PathBuf>,
        #[arg(short, long, value_enum, default_value = "user")]
        scope: WriteScope,
        #[arg(long)]
        json: bool,
    },
    /// Remove an installed plugin from one scope
    #[command(visible_aliases = ["remove", "rm"])]
    Uninstall {
        plugin: String,
        #[arg(short, long, value_enum, default_value = "user")]
        scope: WriteScope,
        /// Keep the plugin's persistent data directory
        #[arg(long)]
        keep_data: bool,
        #[arg(long)]
        json: bool,
    },
    /// Remove auto-installed dependencies that are no longer needed
    #[command(visible_alias = "autoremove")]
    Prune {
        #[arg(short, long, value_enum, default_value = "user")]
        scope: WriteScope,
        /// List what would be removed without removing it
        #[arg(long)]
        dry_run: bool,
        /// Remove without an interactive confirmation
        #[arg(short, long)]
        yes: bool,
    },
    /// Update an installed plugin from its marketplace
    Update {
        plugin: String,
        #[arg(short, long, value_enum)]
        scope: Option<WriteScope>,
        #[arg(long)]
        json: bool,
    },
    /// Enable an installed plugin
    Enable {
        plugin: String,
        #[arg(short, long, value_enum)]
        scope: Option<WriteScope>,
        #[arg(long)]
        json: bool,
    },
    /// Disable a plugin or all enabled plugins
    Disable {
        plugin: Option<String>,
        /// Disable every enabled plugin in the current project
        #[arg(short, long)]
        all: bool,
        #[arg(short, long, value_enum)]
        scope: Option<WriteScope>,
        #[arg(long)]
        json: bool,
    },
    /// Register and list marketplaces
    Marketplace {
        #[command(subcommand)]
        command: MarketplaceCommand,
    },
}

impl ManagementCommand {
    pub async fn run(
        self,
        cwd: &Path,
        config: Option<&Path>,
        sources: InstructionSources,
        inline: &[PathBuf],
        settings: &Settings,
        trust_workspace: bool,
    ) -> Result<(), String> {
        let store = manage::Store::new(cwd, config, sources, &settings.permissions)
            .with_managed(&settings.managed_plugins);
        let _mutation = match &self {
            Self::List { .. }
            | Self::Init(_)
            | Self::Tag(_)
            | Self::Details { .. }
            | Self::Configure { .. }
            | Self::Prune { .. }
            | Self::Marketplace {
                command: MarketplaceCommand::List { .. },
            } => None,
            _ => Some(store.lock_mutations()?),
        };
        let (list_json, available, data_size) = match self {
            Self::Init(options) => {
                if !settings.managed_plugins.allows_skills_directory() {
                    return Err("Plugins from ~/.claude/skills/ are blocked by your organization's managed settings.".into());
                }
                return options.run(cwd, config);
            }
            Self::Tag(options) => {
                let (report, result) = options.run(cwd, &settings.permissions).await;
                if !report.is_empty() {
                    println!("{}", tui::safe_text(report.trim_end()));
                }
                return result.map_err(|error| {
                    let error = tui::safe_text(&error);
                    if let Some((summary, detail)) = error.split_once('\n') {
                        println!("{detail}");
                        summary.into()
                    } else {
                        error
                    }
                });
            }
            Self::Details { name } => {
                return details::show(
                    &name,
                    store,
                    config,
                    inline,
                    &settings.permissions,
                    trust_workspace,
                    settings.managed_plugins.allows_skills_directory(),
                );
            }
            Self::Configure {
                plugin,
                json,
                values_stdin,
            } => {
                let catalog = Catalog::discover(
                    cwd,
                    config,
                    sources,
                    inline,
                    settings,
                    &settings.permissions,
                    trust_workspace,
                );
                let entry = catalog.configuration_entry(&plugin, cwd, sources)?;
                return configure::run(store, &entry, settings, json, values_stdin);
            }
            Self::Install {
                plugin,
                marketplace,
                scope,
                json,
            } => {
                return store
                    .install(&plugin, marketplace.as_deref(), scope, json, settings)
                    .await;
            }
            Self::Uninstall {
                plugin,
                scope,
                keep_data,
                json,
            } => {
                if let Some((id, _)) = store.skills_dir_plugin_id(&plugin)?
                    && (plugin == id || !store.has_installation_in_scope(&plugin, scope)?)
                {
                    let message = Err(format!(
                        "{id} is loaded from a skills directory. Use noa-code plugin disable {id} to turn it off, or delete its directory to remove it."
                    ));
                    return manage::report(
                        "uninstall",
                        json,
                        &message,
                        serde_json::json!({"plugin":plugin,"scope":scope.record_scope().label(),"failureCode":"directory_loaded"}),
                    );
                }
                return store.uninstall(&plugin, scope, keep_data, json);
            }
            Self::Prune {
                scope,
                dry_run,
                yes,
            } => {
                return store.prune(scope, dry_run, yes);
            }
            Self::Update {
                plugin,
                scope,
                json,
            } => {
                return store
                    .update_plugin(&plugin, scope, json, settings, trust_workspace)
                    .await;
            }
            Self::Enable {
                plugin,
                scope,
                json,
            } => {
                return store.toggle(Action::Enable, &plugin, scope, json, None);
            }
            Self::Disable {
                plugin,
                all,
                scope,
                json,
            } => {
                let plugin = match (plugin, all, scope) {
                    (Some(_), true, _) => {
                        return Err("--all can't be used with a plugin name".into());
                    }
                    (None, true, Some(_)) => return Err("Cannot use --scope with --all".into()),
                    (None, true, None) => return store.disable_all(json),
                    (None, false, _) => {
                        return Err(
                            "Please specify a plugin name or use --all to disable all plugins"
                                .into(),
                        );
                    }
                    (Some(plugin), false, _) => plugin,
                };
                let catalog = Catalog::discover(
                    cwd,
                    config,
                    sources,
                    inline,
                    settings,
                    &settings.permissions,
                    trust_workspace,
                );
                return store.toggle(
                    Action::Disable,
                    &plugin,
                    scope,
                    json,
                    Some(&catalog.reverse_dependencies),
                );
            }
            Self::Marketplace { command } => {
                return store.marketplace(command).await;
            }
            Self::List {
                json,
                available,
                data_size,
            } => (json, available, data_size),
        };
        list(
            store,
            (cwd, config, sources),
            inline,
            settings,
            trust_workspace,
            (list_json, available, data_size),
        )
    }
}

fn list(
    store: manage::Store<'_>,
    (cwd, config, sources): (&Path, Option<&Path>, InstructionSources),
    inline: &[PathBuf],
    settings: &Settings,
    trust_workspace: bool,
    (list_json, available, data_size): (bool, bool, Option<Option<String>>),
) -> Result<(), String> {
    let catalog = Catalog::discover(
        cwd,
        config,
        sources,
        inline,
        settings,
        &settings.permissions,
        trust_workspace,
    );
    for notice in &catalog.notices {
        eprintln!("{}", tui::safe_text(notice));
    }
    for error in &catalog.errors {
        eprintln!("Cannot load plugin: {}", tui::safe_text(error));
    }
    let project_notice = if sources.project
        && !trust_workspace
        && settings.managed_plugins.allows_skills_directory()
    {
        let path = cwd.join(".claude/skills");
        let count = skills_dir::directories(&path, Scope::Project, &settings.permissions)
            .map_err(|error| format!("Cannot read the project skills directory: {error}"))?
            .len();
        (count > 0).then(|| format!(
            "Skipped {count} project plugin(s) in .claude/skills. Pass --trust-project-instructions to load them."
        ))
    } else {
        None
    };
    if list_json {
        print_json_listing(store, &catalog, (available, data_size), project_notice)
    } else {
        print_text_listing(&catalog, project_notice);
        Ok(())
    }
}

fn print_json_listing(
    store: manage::Store<'_>,
    catalog: &Catalog,
    (available, data_size): (bool, Option<Option<String>>),
    project_notice: Option<String>,
) -> Result<(), String> {
    let mut listing = store.list_json(
        &catalog.entries,
        available,
        data_size.as_ref().map(|id| id.as_deref()),
    )?;
    let installed = if available {
        &mut listing["installed"]
    } else {
        &mut listing
    }
    .as_array_mut()
    .expect("installed plugin rows");
    let first_installed = catalog
        .entries
        .partition_point(|entry| entry.install.scope == Scope::Session);
    installed.splice(
        first_installed..first_installed,
        catalog.inline_failures.iter().map(failed_inline_json),
    );
    if let Some(notice) = project_notice {
        installed.push(json!({
            "id":"(suppressed)@skills-dir","version":"unknown","scope":"project",
            "enabled":false,"installPath":"","notes":[notice],
            "noteDetails":[{"type":"project-scope-suppressed-untrusted"}]
        }));
    }
    serde_json::to_writer_pretty(io::stdout().lock(), &listing)
        .map_err(|error| error.to_string())?;
    println!();
    Ok(())
}

fn print_text_listing(catalog: &Catalog, project_notice: Option<String>) {
    if catalog.entries.is_empty() {
        println!("No plugins installed.");
    }
    for (session, heading) in [
        (false, "Installed plugins:"),
        (true, "Session-only plugins:"),
    ] {
        let mut entries = catalog
            .entries
            .iter()
            .filter(|entry| (entry.install.scope == Scope::Session) == session)
            .peekable();
        if entries.peek().is_some() {
            println!("{heading}");
        }
        for entry in entries {
            let managed = if entry.locked && entry.install.scope != Scope::Managed {
                " · managed settings"
            } else {
                ""
            };
            println!(
                "  {} · {} · {} · {}{managed}",
                tui::safe_text(&entry.id),
                tui::safe_text(&entry.install.version),
                entry.install.scope.label(),
                if entry.enabled { "enabled" } else { "disabled" },
            );
        }
    }
    if let Some(notice) = project_notice {
        println!("{notice}");
    }
}
