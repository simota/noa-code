use crate::tui;

pub(crate) mod archives;
mod catalog;
mod cli;
mod command;
mod configure;
mod dependencies;
mod details;
pub(crate) mod eval;
mod git;
mod hosted;
mod ids;
mod installation;
mod loading;
mod local_marketplace;
mod manage;
#[cfg(test)]
mod managed_policy_tests;
mod official;
mod registry;
mod renames;
mod session_command;
mod skills_dir;
mod tag;
pub mod validate;
pub(crate) use catalog::ManagedPluginReport;
pub use catalog::{Catalog, DependencyReload};
use catalog::{LoadedPlugin, dependency_summary};
pub use cli::{Command, ManagementCommand};
use dependencies::Dependency;
use ids::{component, plugin_id};
pub(crate) use installation::InstalledPlugin;
use installation::{Entry, Installation, Scope, failed_inline_json};
use loading::{
    cached_marketplace_entry, cached_plugin_directory, installed_plugin, installed_plugin_with,
    seed_cached_plugin,
};
use local_marketplace::{
    LocalMarketplacePlugin, local_marketplace, local_marketplace_plugin, marketplace_entry,
    marketplace_plugin_path, relative_plugin_directory,
};
pub(crate) use manage::{Action, SessionOffer, Store, WriteScope};
pub(crate) use official::{
    is_official_anthropic_marketplace, official_channel_marketplace, official_skill_marketplace,
};
pub use registry::environment_directories;
use registry::read_registry;
pub(crate) use registry::{SEED_DIR_FIELD, registry_root, seed_directories};
pub(crate) use session_command::{
    MarketplaceEdit, SESSION_HELP, SessionCommand, SessionEdit, direct_git_source,
    session_marketplaces, session_tag, slash_command,
};
