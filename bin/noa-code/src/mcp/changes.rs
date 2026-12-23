use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Notify;

use super::config_files::report_cache_error;
use super::definition::{Declaration, Definition, ProjectBlock};
use super::server_entry::{Inventory, NO_MCP_URL, ServerEntry};
use super::server_names::server_name;
use super::{Connections, policy, sdk};

pub(super) enum ChangeSource {
    Menu,
    Sdk { can_connect: bool },
}

impl Connections {
    pub fn sdk_startup(&self) -> Vec<ConnectionAttempt> {
        let mut inventory = self.inventory.write().expect("MCP servers");
        inventory
            .entries
            .iter_mut()
            .filter_map(|(name, entry)| {
                if entry.definition.sdk() && entry.state == "pending" && entry.pending.is_none() {
                    let (connecting, attempt) =
                        self.connecting(name, entry.definition.clone(), true);
                    *entry = connecting;
                    Some(attempt)
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn register_sdk(&self, names: &[Value]) -> Result<Vec<ConnectionAttempt>, String> {
        let names = names
            .iter()
            .map(|name| name.as_str().filter(|name| server_name(name)))
            .collect::<Option<Vec<_>>>()
            .ok_or("Invalid SDK MCP server name")?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        if self
            .policy
            .as_ref()
            .and_then(|policy| policy.sdk_host.as_ref())
            .is_none()
        {
            return Err("SDK MCP servers require a streaming host".into());
        }
        let mut inventory = self.inventory.write().expect("MCP servers");
        let mut attempts = Vec::new();
        for name in names {
            let previous = inventory.entries.get(name);
            if let Some(previous) = previous {
                if previous.definition.sdk() {
                    continue;
                }
                previous.retire();
            }
            let definition = Arc::new(Definition {
                value: json!({"type":"sdk","name":name}),
                managed: true,
                source: "dynamic",
                sdk_tools: Some(sdk::ToolPolicies::default()),
                plugin: None,
                startup_plugin: false,
                declaration: Declaration::Default,
                scope_conflict: None,
            });
            let entry = if inventory.disabled.contains(name) {
                Arc::new(ServerEntry::unavailable(definition, "disabled", None))
            } else {
                let (entry, attempt) = self.connecting(name, definition, previous.is_none());
                attempts.push(attempt);
                entry
            };
            inventory.entries.insert(name.to_owned(), entry);
        }
        self.changes.notify_waiters();
        Ok(attempts)
    }

    pub fn begin_connection_change(
        &self,
        request: &Value,
        can_connect: bool,
    ) -> Result<Option<ConnectionAttempt>, String> {
        let command = request["subtype"].as_str().expect("MCP connection control");
        let name = request["serverName"]
            .as_str()
            .ok_or_else(|| format!("{command}: serverName must be a string"))?;
        let enabled = if command == "mcp_toggle" {
            Some(
                request["enabled"]
                    .as_bool()
                    .ok_or("mcp_toggle: enabled must be a boolean")?,
            )
        } else {
            None
        };
        self.begin_change(name, enabled, ChangeSource::Sdk { can_connect })
    }

    pub fn begin_set_servers(&self, request: &Value) -> Result<ServerChanges, String> {
        let definitions = request["servers"]
            .as_object()
            .filter(|servers| servers.values().all(Value::is_object))
            .ok_or("mcp_set_servers: servers must be an object of config objects")?;
        let mut changes = ServerChanges::default();
        let Some(policy) = &self.policy else {
            return if definitions.is_empty() {
                Ok(changes)
            } else {
                Err("MCP is unavailable in this session".into())
            };
        };
        let mut accepted = BTreeMap::new();
        for (name, config) in definitions {
            let error = if !server_name(name) {
                Some("Invalid MCP server name")
            } else if config["type"] == "sdk" {
                policy
                    .sdk_host
                    .is_none()
                    .then_some("SDK MCP servers require a streaming host")
            } else if !policy.admission.allows(name, config) {
                Some(policy::BLOCKED)
            } else {
                None
            };
            if let Some(error) = error {
                changes.errors.insert(name.clone(), error.into());
            } else {
                let mut config = config.clone();
                if config.get("type").is_none() {
                    config["type"] = json!("stdio");
                }
                match Definition::new(config, "dynamic", true) {
                    Ok(definition) => {
                        accepted.insert(name, definition);
                    }
                    Err(error) => {
                        changes.errors.insert(name.clone(), error);
                    }
                }
            }
        }
        let mut inventory = self.inventory.write().expect("MCP servers");
        let Inventory { entries, disabled } = &mut *inventory;
        entries.retain(|name, entry| {
            if entry.definition.managed && !accepted.contains_key(name) {
                entry.retire();
                changes.removed.push(name.clone());
                false
            } else {
                true
            }
        });
        for (name, definition) in accepted {
            let previous = entries.get(name);
            if let Some(previous) = previous {
                if let (Some(old), Some(new)) =
                    (&previous.definition.sdk_tools, &definition.sdk_tools)
                {
                    if definition.value.get("tools").is_some() {
                        old.replace(new);
                    }
                    continue;
                }
                if previous.definition.managed && previous.definition.value == definition.value {
                    continue;
                }
                previous.retire();
            }
            changes.added.push(name.clone());
            let definition = Arc::new(definition);
            let entry = if disabled.contains(name) {
                changes
                    .errors
                    .insert(name.clone(), "Server status: disabled".into());
                Arc::new(ServerEntry::unavailable(definition, "disabled", None))
            } else {
                let (connecting, attempt) = self.connecting(name, definition, previous.is_none());
                changes.attempts.push(attempt);
                connecting
            };
            entries.insert(name.clone(), entry);
        }
        self.changes.notify_waiters();
        Ok(changes)
    }

    pub(super) fn begin_change(
        &self,
        name: &str,
        enabled: Option<bool>,
        source: ChangeSource,
    ) -> Result<Option<ConnectionAttempt>, String> {
        let mut inventory = self.inventory.write().expect("MCP servers");
        let key = inventory
            .key(name)
            .map(str::to_owned)
            .ok_or_else(|| format!("Server not found: {name}"))?;
        let name = key.as_str();
        let Inventory { entries, disabled } = &mut *inventory;
        let entry = entries.get_mut(name).expect("resolved MCP server");
        let policy = self.policy.as_ref().expect("configured MCP servers");
        let menu = matches!(source, ChangeSource::Menu);
        if enabled == Some(false) {
            if menu {
                policy.save_enabled(name, entry.definition.label(name), false)?;
            }
            policy.clear_cache(name, &entry.definition);
            disabled.insert(name.to_owned());
            if entry.state != "disabled" {
                entry.retire();
                *entry = Arc::new(ServerEntry::unavailable(
                    entry.definition.clone(),
                    "disabled",
                    None,
                ));
                self.changes.notify_waiters();
            }
            return Ok(None);
        }
        if enabled.is_none() && entry.state == "disabled" {
            return Err(format!(
                "MCP server {name} is disabled — enable it (mcp_toggle) before reconnecting"
            ));
        }
        if enabled.is_none() && entry.definition.sdk() {
            return Err("Use mcp_toggle to reconnect SDK MCP servers".into());
        }
        if let Some(block) = entry.project_block
            && !(menu
                && matches!(block, ProjectBlock::Approval | ProjectBlock::Rejected)
                && policy
                    .request_project_approval(name, &entry.definition)
                    .is_none())
        {
            return Err(block.reason().into());
        }
        if enabled == Some(true) && matches!(entry.presented_state(), "connected" | "cached") {
            return Ok(None);
        }
        if matches!(source, ChangeSource::Sdk { can_connect: false }) {
            return Err("Too many pending MCP requests".into());
        }
        if enabled == Some(true) {
            if menu {
                policy.save_enabled(name, entry.definition.label(name), true)?;
            }
            disabled.remove(name);
            if menu && entry.definition.url_placeholder() {
                *entry = Arc::new(ServerEntry::unavailable(
                    entry.definition.clone(),
                    "pending",
                    None,
                ));
                self.changes.notify_waiters();
                return Ok(None);
            }
        }
        let attempt = self.restart_connection(name, entry, enabled.is_none());
        self.changes.notify_waiters();
        Ok(Some(attempt))
    }

    pub(super) fn restart_connection(
        &self,
        name: &str,
        entry: &mut Arc<ServerEntry>,
        clear_cache: bool,
    ) -> ConnectionAttempt {
        let definition = entry.definition.clone();
        if clear_cache && entry.cached.is_none() {
            self.policy
                .as_ref()
                .expect("configured MCP servers")
                .clear_cache(name, &definition);
        }
        entry.retire();
        let (connecting, attempt) = self.connecting(name, definition, false);
        *entry = connecting;
        attempt
    }

    pub(super) fn connecting(
        &self,
        name: &str,
        definition: Arc<Definition>,
        initial: bool,
    ) -> (Arc<ServerEntry>, ConnectionAttempt) {
        let pending = Arc::new(Notify::new());
        let mut connecting = ServerEntry::unavailable(definition.clone(), "pending", None);
        connecting.pending = Some(pending.clone());
        connecting.initial_connection = initial;
        (
            Arc::new(connecting),
            ConnectionAttempt {
                connections: self.clone(),
                name: name.to_owned(),
                definition,
                pending,
                refresh_seen_ms: None,
            },
        )
    }
}

#[derive(Default)]
pub struct ServerChanges {
    added: Vec<String>,
    removed: Vec<String>,
    errors: BTreeMap<String, String>,
    pub(super) attempts: Vec<ConnectionAttempt>,
}

impl ServerChanges {
    pub fn take_sdk_attempts(&mut self) -> Vec<ConnectionAttempt> {
        let attempts = std::mem::take(&mut self.attempts);
        let (sdk, external) = attempts
            .into_iter()
            .partition(|attempt| attempt.definition.sdk());
        self.attempts = external;
        sdk
    }

    pub async fn finish(mut self) -> Value {
        let mut pending = tokio::task::JoinSet::new();
        for attempt in self.attempts {
            pending.spawn(async move {
                let name = attempt.name.clone();
                (name, attempt.finish().await)
            });
        }
        while let Some(result) = pending.join_next().await {
            let (name, result) = result.expect("MCP connection task");
            if let Err(error) = result {
                self.errors.insert(name, error);
            }
        }
        json!({"added":self.added,"removed":self.removed,"errors":self.errors})
    }
}

pub struct ConnectionAttempt {
    pub(super) connections: Connections,
    pub(super) name: String,
    pub(super) definition: Arc<Definition>,
    pub(super) pending: Arc<Notify>,
    pub(super) refresh_seen_ms: Option<u64>,
}

impl ConnectionAttempt {
    pub async fn finish(self) -> Result<(), String> {
        let policy = self
            .connections
            .policy
            .as_ref()
            .expect("MCP connection policy");
        let superseded = || format!("MCP connection change superseded: {}", self.name);
        let cache = policy.cache_key(&self.name, &self.definition);
        let slots = policy.slots_for(&self.definition);
        let mut discovered = tokio::select! {
            biased;
            _ = self.pending.notified() => return Err(superseded()),
            discovered = policy.discover(&self.name, self.definition, &policy.cwd, slots) => discovered,
        };
        let mut inventory = self.connections.inventory.write().expect("MCP servers");
        let Some(current) = inventory.entries.get_mut(&self.name).filter(|entry| {
            entry
                .pending
                .as_ref()
                .is_some_and(|pending| Arc::ptr_eq(pending, &self.pending))
        }) else {
            return Err(superseded());
        };
        let result = if discovered.state == "connected" {
            Ok(())
        } else if discovered.definition.url_placeholder() {
            discovered.state = "failed";
            discovered.detail = Some(NO_MCP_URL.into());
            Err(NO_MCP_URL.into())
        } else {
            Err(discovered.detail.clone().expect("MCP connection error"))
        };
        let updates = discovered.control.as_ref().map(|control| {
            let mut updates = control.inventory_updates();
            let initial = *updates.borrow_and_update();
            (updates, initial)
        });
        if let Some((cache, key)) = &cache {
            let update = if let Some(control) = &discovered.control {
                cache.save(key, control.discovery_tools())
            } else if let Some(seen_ms) = self.refresh_seen_ms {
                cache.refresh_failed(key, seen_ms)
            } else if discovered.state == "needs-auth" {
                cache.clear(key)
            } else {
                Ok(())
            };
            if let Err(error) = update {
                report_cache_error(&error);
            }
        }
        discovered.initial_connection = current.initial_connection;
        if self.refresh_seen_ms.is_some()
            && result.is_err()
            && let Some(hit) = &current.cached
        {
            discovered = ServerEntry::from_cache(current.definition.clone(), hit.clone(), policy);
        }
        let discovered = Arc::new(discovered);
        *current = discovered.clone();
        if let Some(updates) = updates {
            self.connections.watch_inventory_updates(
                self.name,
                &discovered,
                updates,
                cache.map(|(_, key)| key),
            );
        }
        self.connections.changes.notify_waiters();
        result
    }
}
