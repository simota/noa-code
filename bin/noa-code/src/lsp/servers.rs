use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use noa_code_tools::LocalPlugin;
use serde_json::Value;
use tokio::sync::Mutex;

use super::{Config, State, timeout};
use crate::settings::repository_worktree;

#[derive(Clone, Default)]
pub(crate) struct Servers(Arc<RwLock<Catalog>>);

type Connections = BTreeMap<String, Arc<Mutex<State>>>;

#[derive(Default)]
struct Catalog {
    servers: Vec<Arc<Server>>,
    worktrees: BTreeMap<PathBuf, Connections>,
}

pub(crate) struct WorktreeLease {
    catalog: Servers,
    root: PathBuf,
}

impl Drop for WorktreeLease {
    fn drop(&mut self) {
        self.catalog
            .0
            .write()
            .expect("language server catalog")
            .worktrees
            .remove(&self.root);
    }
}

impl Servers {
    pub(crate) fn available(&self) -> bool {
        !self
            .0
            .read()
            .expect("language server catalog")
            .servers
            .is_empty()
    }

    pub(crate) fn lease_worktree(&self, root: &Path) -> WorktreeLease {
        self.0
            .write()
            .expect("language server catalog")
            .worktrees
            .insert(root.into(), Connections::default());
        WorktreeLease {
            catalog: self.clone(),
            root: root.into(),
        }
    }

    pub(super) fn worktree_connection(
        &self,
        root: &Path,
        server: &Arc<Server>,
    ) -> Option<Arc<Mutex<State>>> {
        let mut catalog = self.0.write().expect("language server catalog");
        if !catalog
            .servers
            .iter()
            .any(|known| Arc::ptr_eq(known, server))
        {
            return None;
        }
        Some(
            catalog
                .worktrees
                .get_mut(root)?
                .entry(server.id.clone())
                .or_default()
                .clone(),
        )
    }

    pub(crate) async fn replace_plugins(
        &self,
        plugins: &[LocalPlugin],
        cwd: &Path,
    ) -> (usize, Vec<String>) {
        let project = repository_worktree(cwd).unwrap_or(cwd);
        let mut errors = Vec::new();
        let (count, retired) = {
            let mut catalog = self.0.write().expect("language server catalog");
            let mut previous = std::mem::take(&mut catalog.servers);
            let mut servers = Vec::<Arc<Server>>::new();
            for plugin in plugins {
                for (name, entry) in plugin.lsp_servers() {
                    let id = format!("{}:{name}", plugin.name());
                    let parsed = configured(entry, plugin, project);
                    match parsed {
                        Ok(config) => {
                            if servers.iter().any(|server| server.id == id) {
                                continue;
                            }
                            let old = previous.iter().position(|server| {
                                server.id == id
                                    && server.plugin == plugin.root()
                                    && server.config == config
                            });
                            let server =
                                old.map(|index| previous.remove(index)).unwrap_or_else(|| {
                                    Arc::new(Server {
                                        id,
                                        plugin: plugin.root().to_owned(),
                                        config,
                                        state: Arc::default(),
                                    })
                                });
                            servers.push(server);
                        }
                        Err(error) => errors.push(format!("{id}: {error}")),
                    }
                }
            }
            let count = servers.len();
            catalog.servers = servers;
            let mut retired = Vec::new();
            for server in previous {
                let limit = timeout(server.config.shutdown_timeout);
                retired.push((server.state.clone(), limit));
                for states in catalog.worktrees.values_mut() {
                    if let Some(state) = states.remove(&server.id) {
                        retired.push((state, limit));
                    }
                }
            }
            (count, retired)
        };
        for (state, limit) in retired {
            if let Ok(mut state) = state.try_lock()
                && let Some(connection) = state.connection.take()
            {
                connection.shutdown(limit).await;
            }
        }
        (count, errors)
    }

    pub(super) fn route(&self, file: &Path) -> Option<(Arc<Server>, String)> {
        let name = file.file_name()?.to_str()?;
        let servers = self.0.read().expect("language server catalog");
        servers
            .servers
            .iter()
            .filter_map(|server| {
                let (suffix, language) = server
                    .config
                    .extension_to_language
                    .iter()
                    .filter(|(suffix, _)| name.ends_with(suffix.as_str()))
                    .max_by_key(|(suffix, _)| suffix.len())?;
                Some((server, language, suffix.len()))
            })
            .fold(None, |best, (server, language, length)| {
                if best.as_ref().is_none_or(|(_, _, known)| length > *known) {
                    Some((server, language, length))
                } else {
                    best
                }
            })
            .map(|(server, language, _)| (server.clone(), language.clone()))
    }
}

fn configured(entry: &Value, plugin: &LocalPlugin, project: &Path) -> Result<Config, String> {
    let config = Config::parse(entry)?.with_user_config(plugin.user_config_strings());
    config.for_project(plugin.root(), project)?;
    Ok(config)
}

pub(crate) fn plugin_has_server(plugins: &[LocalPlugin], cwd: &Path) -> bool {
    let project = repository_worktree(cwd).unwrap_or(cwd);
    plugins.iter().any(|plugin| {
        plugin
            .lsp_servers()
            .values()
            .any(|entry| configured(entry, plugin, project).is_ok())
    })
}

pub(super) struct Server {
    pub(super) id: String,
    pub(super) plugin: PathBuf,
    pub(super) config: Config,
    pub(super) state: Arc<Mutex<State>>,
}
