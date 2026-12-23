use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;

use noa_code_core::Block;
use noa_code_tools::mcp::{ChannelEvent, ChannelListener, ChannelRelay};
use serde_json::{Map, Value};
use tokio::sync::mpsc;

use super::Definition;

pub(crate) mod permission;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Entry {
    Server(String),
    Plugin(String),
}

impl FromStr for Entry {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if let Some(name) = value
            .strip_prefix("server:")
            .filter(|name| super::server_name(name))
        {
            return Ok(Self::Server(name.into()));
        }
        if let Some(id) = value.strip_prefix("plugin:")
            && let Some((plugin, marketplace)) = id.split_once('@')
            && [plugin, marketplace].into_iter().all(super::server_name)
        {
            return Ok(Self::Plugin(id.into()));
        }
        Err("Use server:<name> or plugin:<name>@<marketplace> for an MCP channel")
    }
}

impl fmt::Display for Entry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(name) => write!(formatter, "server:{name}"),
            Self::Plugin(id) => write!(formatter, "plugin:{id}"),
        }
    }
}

pub(crate) struct Policy {
    pub enabled: bool,
    allowed_plugins: BTreeSet<String>,
    require_official: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Approval {
    OfficialPlugin,
    Explicit,
}

impl Policy {
    pub(crate) fn managed(layers: &[Map<String, Value>]) -> Self {
        let effective = |key| layers.iter().rev().find_map(|layer| layer.get(key));
        let enabled = layers.is_empty() || effective("channelsEnabled") == Some(&Value::Bool(true));
        let configured = effective("allowedChannelPlugins");
        let allowed_plugins = match configured {
            Some(entries) => entries
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let plugin = entry["plugin"].as_str()?;
                    let marketplace = entry["marketplace"].as_str()?;
                    [plugin, marketplace]
                        .into_iter()
                        .all(super::server_name)
                        .then(|| format!("{plugin}@{marketplace}"))
                })
                .collect(),
            None => ["telegram", "discord", "imessage", "fakechat"]
                .into_iter()
                .map(|plugin| format!("{plugin}@claude-plugins-official"))
                .collect(),
        };
        Self {
            enabled,
            allowed_plugins,
            require_official: configured.is_none(),
        }
    }

    pub(crate) fn approval(&self, entry: &Entry) -> Option<Approval> {
        (self.enabled && matches!(entry, Entry::Plugin(id) if self.allowed_plugins.contains(id)))
            .then_some(if self.require_official {
                Approval::OfficialPlugin
            } else {
                Approval::Explicit
            })
    }
}

pub(super) struct Session {
    entries: BTreeMap<Entry, Approval>,
    sender: mpsc::Sender<ChannelEvent>,
    receiver: Mutex<mpsc::Receiver<ChannelEvent>>,
    pub(super) relay: ChannelRelay,
}

impl Session {
    pub(super) fn new(entries: BTreeMap<Entry, Approval>) -> Option<Self> {
        if entries.is_empty() {
            return None;
        }
        let (sender, receiver) = mpsc::channel(32);
        Some(Self {
            entries,
            sender,
            receiver: Mutex::new(receiver),
            relay: ChannelRelay::default(),
        })
    }

    pub(super) fn listener(&self, name: &str, definition: &Definition) -> Option<ChannelListener> {
        let (entry, official) = if let Some(plugin) = &definition.plugin {
            (
                Entry::Plugin(plugin.id.clone()?),
                plugin.official_channel_source,
            )
        } else {
            (Entry::Server(name.into()), false)
        };
        let enabled = self
            .entries
            .get(&entry)
            .is_some_and(|approval| *approval == Approval::Explicit || official);
        enabled.then(|| {
            ChannelListener::new(definition.label(name), self.sender.clone())
                .with_relay(self.relay.clone())
        })
    }

    pub(super) fn pending(&self) -> bool {
        !self
            .receiver
            .lock()
            .expect("MCP channel receiver")
            .is_empty()
    }

    pub(super) fn take(&self, active: impl Fn(&str) -> bool) -> Vec<Block> {
        let mut received = self.receiver.lock().expect("MCP channel receiver");
        let mut blocks = Vec::new();
        let queued = received.len();
        for _ in 0..queued {
            let Ok(event) = received.try_recv() else {
                break;
            };
            if !active(&event.source) {
                continue;
            }
            let source = escape(&event.source);
            let mut text = format!("<channel source=\"{source}\"");
            for (key, value) in event.meta {
                text.push_str(&format!(" {key}=\"{}\"", escape(&value)));
            }
            text.push_str(">\n");
            text.push_str(&escape(&event.content));
            text.push_str("\n</channel>");
            blocks.push(Block::ModelContext(text));
        }
        blocks
    }
}

pub(super) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) fn notice(context: &str) -> Option<String> {
    let (source, rest) = context
        .strip_prefix("<channel source=\"")?
        .split_once('"')?;
    let (_, body) = rest.split_once(">\n")?;
    let first = body
        .strip_suffix("\n</channel>")?
        .lines()
        .find(|line| !line.trim().is_empty())?;
    let decoded = first
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&");
    let summary: String = decoded.trim().chars().take(200).collect();
    Some(format!("{source} · {summary}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn managed_channel_policy_replaces_the_default_allowlist() {
        let official = "plugin:telegram@claude-plugins-official".parse().unwrap();
        let internal = "plugin:alerts@internal-market".parse().unwrap();
        let server = "server:alerts".parse().unwrap();
        assert!("plugin:telegram".parse::<Entry>().is_err());
        assert!("server:hello world".parse::<Entry>().is_err());
        let defaults = Policy::managed(&[]);
        assert!(defaults.enabled);
        assert_eq!(defaults.approval(&official), Some(Approval::OfficialPlugin));
        assert_eq!(defaults.approval(&internal), None);
        assert_eq!(defaults.approval(&server), None);
        let empty = Map::new();
        assert!(!Policy::managed(&[empty]).enabled);
        let managed = json!({"channelsEnabled":true,"allowedChannelPlugins":[{"plugin":"alerts","marketplace":"internal-market"}]});
        let policy = Policy::managed(&[managed.as_object().unwrap().clone()]);
        assert!(policy.enabled);
        assert_eq!(policy.approval(&internal), Some(Approval::Explicit));
        assert_eq!(policy.approval(&official), None);
        assert_eq!(policy.approval(&server), None);
    }

    #[test]
    fn default_channel_approval_checks_installed_plugin_provenance() {
        let id = "telegram@claude-plugins-official";
        let entry = Entry::Plugin(id.into());
        let mut definition =
            Definition::new(json!({"command":"fixture"}), "plugin", false).unwrap();
        definition.plugin = Some(super::super::PluginServer {
            id: Some(id.into()),
            official_channel_source: false,
            label: "plugin:telegram:fixture".into(),
            root: Default::default(),
            project: Default::default(),
            project_adopted: false,
            isolate_provider_environment: false,
            user_config: Default::default(),
        });
        let default =
            Session::new(BTreeMap::from([(entry.clone(), Approval::OfficialPlugin)])).unwrap();
        let explicit = Session::new(BTreeMap::from([(entry, Approval::Explicit)])).unwrap();
        let name = "plugin_telegram_fixture";
        assert!(default.listener(name, &definition).is_none());
        assert!(explicit.listener(name, &definition).is_some());
        definition.plugin.as_mut().unwrap().official_channel_source = true;
        assert!(default.listener(name, &definition).is_some());
    }
}
