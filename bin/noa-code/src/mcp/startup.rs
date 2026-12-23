use std::sync::{Arc, Weak};
use std::time::Duration;

use noa_code_core::mcp_tool_server as tool_server;
use noa_code_tools::mcp;
use tokio::sync::{Notify, watch};

use crate::settings::Settings;

use super::changes::ConnectionAttempt;
use super::config_files::report_cache_error;
use super::definition::Definition;
use super::server_entry::ServerEntry;
use super::{Connections, NAMED_SERVER_MIN_STARTUP_WAIT_MS, startup_wait_override_ms};

impl Connections {
    pub async fn wait_for_startup(
        &self,
        settings: &Settings,
        print: bool,
        streamed: bool,
        explicit_config: bool,
    ) {
        let nonblocking_disabled = settings
            .model_environment("MCP_CONNECTION_NONBLOCKING")
            .as_deref()
            == Some("0");
        if print && let Some(wait_ms) = startup_wait_override_ms(settings) {
            let startup_cap = settings
                .model_environment("MCP_CONNECT_TIMEOUT_MS")
                .and_then(|value| value.parse().ok())
                .unwrap_or(5_000);
            if nonblocking_disabled || self.has_pending_always_load() {
                self.wait_for_connections(Duration::from_millis(startup_cap), |_, entry| {
                    entry.cached.is_none()
                        && (nonblocking_disabled || entry.definition.value["alwaysLoad"] == true)
                })
                .await;
            }
            if wait_ms > 0 {
                self.wait_for_connections(Duration::from_millis(wait_ms), |_, entry| {
                    entry.cached.is_none()
                })
                .await;
            }
            let named_floor = NAMED_SERVER_MIN_STARTUP_WAIT_MS.saturating_sub(wait_ms);
            if named_floor > 0 {
                self.wait_for_connections(Duration::from_millis(named_floor), |name, entry| {
                    entry.cached.is_none() && settings.permissions.names_mcp_server(name)
                })
                .await;
            }
            return;
        }
        let explicit_print = print && explicit_config;
        let block = explicit_print || print && !streamed || nonblocking_disabled;
        let (timeout, default) = if explicit_print {
            ("MCP_TIMEOUT", 30_000)
        } else {
            ("MCP_CONNECT_TIMEOUT_MS", 5_000)
        };
        let millis = settings
            .model_environment(timeout)
            .and_then(|value| value.parse().ok())
            .unwrap_or(default);
        self.wait_for_connections(Duration::from_millis(millis), |_, entry| {
            entry.cached.is_none() && (block || entry.definition.value["alwaysLoad"] == true)
        })
        .await;
    }

    fn has_pending_always_load(&self) -> bool {
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .values()
            .any(|entry| {
                entry.pending.is_some()
                    && entry.cached.is_none()
                    && entry.definition.value["alwaysLoad"] == true
            })
    }

    pub(super) async fn wait_for_connections(
        &self,
        duration: Duration,
        matches: impl Fn(&str, &ServerEntry) -> bool,
    ) {
        let wait = async {
            loop {
                let change = self.changes.notified();
                tokio::pin!(change);
                change.as_mut().enable();
                let pending = self
                    .inventory
                    .read()
                    .expect("MCP servers")
                    .entries
                    .iter()
                    .any(|(name, entry)| entry.pending.is_some() && matches(name, entry));
                if !pending {
                    break;
                }
                change.await;
            }
        };
        let _ = tokio::time::timeout(duration, wait).await;
    }

    pub(crate) async fn wait_for_permission_prompt_tool(&self, settings: &Settings, tool: &str) {
        let server = tool_server(tool).expect("qualified permission prompt tool");
        let millis = settings
            .model_environment("MCP_TIMEOUT")
            .and_then(|value| value.parse().ok())
            .unwrap_or(30_000);
        let duration = Duration::from_millis(millis);
        let _ = tokio::time::timeout(duration, async {
            self.wait_for_connections(duration, |name, _| name == server)
                .await;
            self.entry_for_use(server, duration).await;
        })
        .await;
    }

    pub(super) fn insert(&self, name: String, entry: Arc<ServerEntry>) {
        self.inventory
            .write()
            .expect("MCP servers")
            .entries
            .insert(name, entry);
    }

    pub(super) fn watch_inventory_updates(
        &self,
        name: String,
        entry: &Arc<ServerEntry>,
        (mut updates, mut previous): (
            watch::Receiver<mcp::InventoryVersions>,
            mcp::InventoryVersions,
        ),
        cache_key: Option<String>,
    ) {
        let inventory = Arc::downgrade(&self.inventory);
        let changes = Arc::downgrade(&self.changes);
        let entry = Arc::downgrade(entry);
        let policy = self.policy.as_ref().map(Arc::downgrade);
        tokio::spawn(async move {
            while updates.changed().await.is_ok() {
                let current = *updates.borrow_and_update();
                let tools_changed = current.tools_changed_since(previous);
                previous = current;
                let (Some(inventory), Some(changes), Some(entry)) =
                    (inventory.upgrade(), changes.upgrade(), entry.upgrade())
                else {
                    break;
                };
                let control = entry.control.as_ref().expect("connected MCP server");
                let inventory = inventory.read().expect("MCP servers");
                if control.closed()
                    || !inventory
                        .entries
                        .get(&name)
                        .is_some_and(|current| Arc::ptr_eq(current, &entry))
                {
                    break;
                }
                if tools_changed
                    && let Some(key) = &cache_key
                    && let Some(policy) = policy.as_ref().and_then(Weak::upgrade)
                    && let Some(cache) = &policy.cache
                    && let Err(error) = cache.save(key, control.discovery_tools())
                {
                    report_cache_error(&error);
                }
                changes.notify_waiters();
            }
        });
    }

    pub(super) fn get(&self, name: &str) -> Option<Arc<ServerEntry>> {
        let inventory = self.inventory.read().expect("MCP servers");
        inventory.entries.get(inventory.key(name)?).cloned()
    }

    pub(crate) fn has_server(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub(crate) fn plugin_for_server(&self, name: &str) -> Option<String> {
        let entry = self.get(name)?;
        let label = &entry.definition.plugin.as_ref()?.label;
        let (plugin, _) = label.strip_prefix("plugin:")?.split_once(':')?;
        Some(plugin.to_owned())
    }

    pub(super) async fn entry_for_use(
        &self,
        name: &str,
        duration: Duration,
    ) -> Option<Arc<ServerEntry>> {
        let (key, entry) = {
            let inventory = self.inventory.read().expect("MCP servers");
            let key = inventory.key(name)?;
            (key.to_owned(), inventory.entries[key].clone())
        };
        self.use_cached(&key, entry, duration).await
    }

    pub(super) fn start_cached(
        &self,
        name: &str,
        definition: &Arc<Definition>,
        refresh: bool,
    ) -> Option<Arc<ServerEntry>> {
        let mut inventory = self.inventory.write().expect("MCP servers");
        let entry = inventory.entries.get_mut(name)?;
        if !Arc::ptr_eq(definition, &entry.definition) {
            return None;
        }
        if let Some(hit) = entry.cached.as_ref().filter(|_| entry.pending.is_none()) {
            let mut next = ServerEntry::from_cache(
                definition.clone(),
                hit.clone(),
                self.policy.as_ref().expect("cached MCP server policy"),
            );
            let pending = Arc::new(Notify::new());
            next.pending = Some(pending.clone());
            let attempt = ConnectionAttempt {
                connections: self.clone(),
                name: name.to_owned(),
                definition: definition.clone(),
                pending,
                refresh_seen_ms: refresh.then_some(hit.seen_ms),
            };
            *entry = Arc::new(next);
            tokio::spawn(async move {
                let _ = attempt.finish().await;
            });
        }
        Some(entry.clone())
    }

    pub(super) async fn use_cached(
        &self,
        name: &str,
        entry: Arc<ServerEntry>,
        duration: Duration,
    ) -> Option<Arc<ServerEntry>> {
        if entry.cached.is_none() {
            return Some(entry);
        }
        tokio::time::timeout(duration, async {
            for _ in 0..2 {
                let current = self.start_cached(name, &entry.definition, false)?;
                if current.cached.is_none() {
                    return Some(current);
                }
                self.wait_for_connections(duration, |registered, candidate| {
                    registered == name && std::ptr::eq(candidate, current.as_ref())
                })
                .await;
                let current = self
                    .get(name)
                    .filter(|current| Arc::ptr_eq(&current.definition, &entry.definition))?;
                if current.cached.is_none() {
                    return Some(current);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
    }
}
