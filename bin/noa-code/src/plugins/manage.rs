use std::borrow::Cow;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::{fs, io};

use clap::{Subcommand, ValueEnum};
use noa_code_agent::InstructionSources;
use noa_code_core::file_lock::FileLock;
use noa_code_tools::{PermissionRules, project_root};
use serde_json::{Map, Value, json};

use crate::settings::{
    LocalSettings, lock_personal_file, managed, read_project_object, update_project_object,
    update_settings_file,
};

use super::{
    Installation, Scope, command, component, git, hosted, local_marketplace, marketplace_entry,
    plugin_id, read_registry, registry_root, relative_plugin_directory, tui,
};

const INSTALLED: &str = "installed_plugins.json";
const MARKETPLACES: &str = "known_marketplaces.json";

mod automatic;
mod declared;
mod enable;
mod install;
mod installations;
mod list;
mod marketplace;
mod marketplace_document;
mod plugin_install;
mod plugin_update;
mod prune;
mod refresh;
mod remove;
mod renames;
mod session;
mod toggle;

use declared::SyncMode;
pub(super) use declared::{cache_market, effective_marketplaces};
use marketplace::MarketplaceLocation;
pub(super) use marketplace_document::{
    MarketplaceDocument, check_declared_marketplace_name, marketplace_document,
};
use marketplace_document::{git_marketplace_document, marketplace_name};
use plugin_install::{DependencyMetadata, InstallLocation, InstallSource};
use plugin_update::Release;
pub(crate) use session::SessionOffer;
use toggle::{check_disabled_dependents, locked_plugin};

#[derive(Subcommand)]
pub enum MarketplaceCommand {
    /// Register a Git repository, local directory, or hosted marketplace.json
    Add {
        source: PathBuf,
        #[arg(long, value_enum, default_value = "user")]
        scope: WriteScope,
        /// Limit the Git checkout to the given relative directories
        #[arg(long, num_args = 1.., value_name = "PATH")]
        sparse: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Refresh a registered marketplace or all marketplaces
    Update {
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Remove a marketplace declaration
    #[command(visible_alias = "rm")]
    Remove {
        name: String,
        #[arg(long, value_enum)]
        scope: Option<WriteScope>,
        #[arg(long)]
        json: bool,
    },
    /// List registered marketplaces
    #[command(visible_alias = "ls")]
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum WriteScope {
    User,
    Project,
    Local,
}

impl WriteScope {
    const ORDER: [Self; 3] = [Self::Local, Self::Project, Self::User];

    pub(super) fn record_scope(self) -> Scope {
        match self {
            Self::User => Scope::User,
            Self::Project => Scope::Project,
            Self::Local => Scope::Local,
        }
    }

    pub(super) fn from_record(scope: Scope) -> Option<Self> {
        match scope {
            Scope::User => Some(Self::User),
            Scope::Project => Some(Self::Project),
            Scope::Local => Some(Self::Local),
            _ => None,
        }
    }

    fn selected_by(self, sources: InstructionSources) -> bool {
        match self {
            Self::User => sources.user,
            Self::Project => sources.project,
            Self::Local => sources.local,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Enable,
    Disable,
}

struct ToggleFailure {
    message: String,
    details: Value,
}

struct Failure {
    message: String,
    code: Option<&'static str>,
}

impl Failure {
    fn new(message: impl Into<String>, code: &'static str) -> Self {
        Self {
            message: message.into(),
            code: Some(code),
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self {
            message,
            code: None,
        }
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

impl From<String> for ToggleFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            details: json!({}),
        }
    }
}

impl From<&str> for ToggleFailure {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Store<'a> {
    cwd: &'a Path,
    config: Option<&'a Path>,
    sources: InstructionSources,
    rules: &'a PermissionRules,
    managed_plugins: Option<&'a managed::PluginPolicy>,
}

impl<'a> Store<'a> {
    pub(crate) fn new(
        cwd: &'a Path,
        config: Option<&'a Path>,
        sources: InstructionSources,
        rules: &'a PermissionRules,
    ) -> Self {
        Self {
            cwd,
            config,
            sources,
            rules,
            managed_plugins: None,
        }
    }

    pub(crate) fn with_managed(mut self, policy: &'a managed::PluginPolicy) -> Self {
        self.managed_plugins = Some(policy);
        self
    }

    fn raw_marketplace_policy(self) -> Result<Cow<'a, managed::PluginPolicy>, String> {
        if let Some(policy) = self.managed_plugins {
            Ok(Cow::Borrowed(policy))
        } else {
            managed::PluginPolicy::read(Path::new(managed::DIRECTORY))
                .map(Cow::Owned)
                .map_err(|error| format!("Cannot read managed settings: {error}"))
        }
    }

    fn marketplace_policy(self) -> Result<Cow<'a, managed::PluginPolicy>, String> {
        let policy = self.raw_marketplace_policy()?;
        Ok(match self.resolve_managed_renames(&policy)? {
            Some(resolved) => Cow::Owned(resolved),
            None => policy,
        })
    }

    fn check_plugin_installable(self, id: &str) -> Result<(), Failure> {
        if self.marketplace_policy()?.plugin_state(id) == Some(false) {
            return Err(Failure::new(
                format!("Plugin {id:?} is disabled by managed settings"),
                "managed_policy",
            ));
        }
        Ok(())
    }

    fn check_marketplace_source(self, source: &Value) -> Result<(), Failure> {
        if let Some(reason) = self
            .marketplace_policy()?
            .marketplace_restriction(Some(source))
        {
            return Err(Failure::new(
                format!("The marketplace source {reason}"),
                "managed_policy",
            ));
        }
        Ok(())
    }

    fn check_registered_marketplace(
        self,
        market: &str,
        registration: Option<&Value>,
    ) -> Result<(), Failure> {
        self.marketplace_policy()?
            .check_marketplace(market, registration)
            .map_err(|error| Failure::new(error, "managed_policy"))
    }

    fn registry_root(self) -> Result<PathBuf, String> {
        let dir = registry_root(self.config).ok_or("Cannot locate the plugin registry")?;
        std::path::absolute(dir)
            .map_err(|error| format!("Cannot resolve the plugin registry: {error}"))
    }

    pub(super) fn lock_mutations(self) -> Result<FileLock, String> {
        let root = self.registry_root()?;
        let lock = root.join(".noa-code-plugin-mutations.lock");
        if !self.rules.permits_context_file(&lock) {
            return Err("Cannot access the plugin registry lock".into());
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .and_then(|()| lock_personal_file(&lock))
            .map_err(|error| format!("Cannot lock plugin changes: {error}"))
    }

    fn existing_registry_root(self) -> Result<Option<PathBuf>, String> {
        match self.registry_root()?.canonicalize() {
            Ok(root) => Ok(Some(root)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(format!("Cannot open the plugin registry: {error}")),
        }
    }

    fn read(self, file: &str) -> Result<Option<Value>, String> {
        self.existing_registry_root()?
            .map_or(Ok(None), |root| read_registry(&root, file, self.rules))
    }

    fn settings_path(self, scope: WriteScope) -> Result<(PathBuf, &'static str), String> {
        match scope {
            WriteScope::User => Ok((
                self.config
                    .ok_or("Cannot locate the user settings directory")?
                    .to_owned(),
                "settings.json",
            )),
            WriteScope::Project => Ok((self.cwd.join(".claude"), "settings.json")),
            WriteScope::Local => {
                let local = LocalSettings::for_workspace(self.cwd);
                local
                    .check_personal_file()
                    .map_err(|error| format!("Cannot use local settings: {error}"))?;
                Ok((local.root.join(".claude"), "settings.local.json"))
            }
        }
    }

    fn change_setting(
        self,
        scope: WriteScope,
        key: &str,
        update: impl FnOnce(&mut Map<String, Value>) -> io::Result<()>,
    ) -> Result<(), String> {
        self.change_scope(scope, |root| update(entry_object(root, key)?))
    }

    fn change_scope(
        self,
        scope: WriteScope,
        change: impl FnOnce(&mut Map<String, Value>) -> io::Result<()>,
    ) -> Result<(), String> {
        let (dir, file) = self.settings_path(scope)?;
        if !self.rules.permits_context_file(&dir.join(file)) {
            return Err("Cannot access the requested settings file".into());
        }
        let saved = match scope {
            WriteScope::User => update_settings_file(&dir, file, change),
            _ => update_project_object(&dir, file, change),
        };
        saved.map_err(|error| format!("Cannot save plugin settings: {error}"))
    }

    fn read_scope(self, scope: WriteScope) -> Result<Value, String> {
        let (dir, file) = self.settings_path(scope)?;
        let path = dir.join(file);
        if !self.rules.permits_context_file(&path) {
            return Err("Cannot access the requested settings file".into());
        }
        let contents = if matches!(scope, WriteScope::User) {
            match dir.canonicalize() {
                Ok(root) => read_registry(&root, file, self.rules)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(format!("Cannot open plugin settings: {error}")),
            }
        } else {
            Some(Value::Object(read_project_object(&dir, file).map_err(
                |error| format!("Cannot read plugin settings: {error}"),
            )?))
        };
        Ok(contents.unwrap_or_else(|| json!({})))
    }

    fn catalog(self) -> Result<Map<String, Value>, String> {
        let directory = self.registry_root()?;
        let root = match directory.canonicalize() {
            Ok(root) => root,
            Err(error) if error.kind() == io::ErrorKind::NotFound => directory,
            Err(error) => return Err(format!("Cannot open the plugin registry: {error}")),
        };
        let policy = self.raw_marketplace_policy()?;
        effective_marketplaces(&root, self.rules, &policy)
    }

    pub(crate) fn marketplace_names(self) -> Result<Vec<String>, String> {
        Ok(self.catalog()?.into_iter().map(|(name, _)| name).collect())
    }

    fn installations(self) -> Result<Map<String, Value>, String> {
        let Some(mut registry) = self.read(INSTALLED)? else {
            return Ok(Map::new());
        };
        if registry["version"] != 2 {
            return Err("Unsupported installed plugin registry version".into());
        }
        registry
            .as_object_mut()
            .and_then(|registry| registry.remove("plugins"))
            .and_then(|plugins| match plugins {
                Value::Object(plugins) => Some(plugins),
                _ => None,
            })
            .ok_or("Expected installed plugin records".into())
    }
}

fn utf8_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| "Plugin registry paths must be UTF-8".into())
}

fn entry_object<'a>(
    root: &'a mut Map<String, Value>,
    key: &str,
) -> io::Result<&'a mut Map<String, Value>> {
    root.entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| io::Error::other(format!("Expected a {key} object")))
}

pub(super) fn report(
    operation: &str,
    as_json: bool,
    result: &Result<String, String>,
    details: Value,
) -> Result<(), String> {
    if as_json {
        let mut line = json!({"command":operation,"outcome":if result.is_ok() { "ok" } else { "failed" },
                             "message": match result { Ok(message) | Err(message) => message }});
        if let Value::Object(details) = details {
            line.as_object_mut()
                .expect("plugin command result object")
                .extend(details.into_iter().filter(|(_, value)| !value.is_null()));
        }
        println!("{line}");
    } else if let Ok(message) = result {
        println!("{}", tui::safe_text(message));
    }
    result.as_ref().map(|_| ()).map_err(Clone::clone)
}
