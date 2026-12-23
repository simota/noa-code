use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};

use noa_code_agent::ToolResolution;
use noa_code_core::{Block, Message, Role, Tool, ToolSearchCatalog};

use super::Connections;

mod query;
mod search_tool;
mod wait;
pub(super) use query::search_workspace;
use search_tool::Search;
use wait::WaitForServers;

pub(crate) const NAME: &str = "ToolSearch";
pub(crate) const WAIT_NAME: &str = "WaitForMcpServers";

#[derive(Clone, Copy, Default)]
pub(crate) enum Mode {
    #[default]
    Eager,
    Deferred,
    Threshold(usize),
}

impl Mode {
    pub(crate) fn for_model(
        settings: &crate::settings::Settings,
        provider: crate::providers::Backend,
        model: &str,
    ) -> Self {
        if provider != crate::providers::Backend::Anthropic {
            return Self::Eager;
        }
        let model = settings.request_model(provider, model, settings.permissions.planning());
        let disable_betas = matches!(
            settings
                .model_environment("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
                .as_deref(),
            Some("1" | "true")
        );
        Self::from_config(
            &model,
            settings.model_environment("ENABLE_TOOL_SEARCH").as_deref(),
            disable_betas,
            settings.model_context_window(&model),
        )
    }

    pub(crate) fn from_config(
        model: &str,
        value: Option<&str>,
        disable_betas: bool,
        window: u32,
    ) -> Self {
        if disable_betas || !supports_search(model) {
            return Self::Eager;
        }
        let scale = |percent: u32| {
            Self::Threshold((u64::from(window) * u64::from(percent) * 4 / 100) as usize)
        };
        match value {
            Some("false" | "0") => Self::Eager,
            Some("auto") => scale(10),
            Some(value) if value.starts_with("auto:") => value[5..]
                .parse::<u32>()
                .ok()
                .filter(|percent| *percent <= 100)
                .map_or_else(|| scale(10), scale),
            _ => Self::Deferred,
        }
    }
}

fn supports_search(model: &str) -> bool {
    let model = noa_code_anthropic::strip_extended_context_suffix(model).unwrap_or(model);
    let mut parts = model.split('-');
    if parts.next() != Some("claude") {
        return false;
    }
    let minimum = match parts.next() {
        Some("haiku") => (4, 5),
        Some("opus" | "sonnet") => (4, 0),
        Some("fable") => (5, 0),
        _ => return false,
    };
    let Some(major) = parts.next().and_then(|major| major.parse::<u16>().ok()) else {
        return false;
    };
    let minor = parts
        .next()
        .and_then(|minor| minor.parse::<u16>().ok())
        .unwrap_or(0);
    (major, minor) >= minimum
}

#[derive(Default)]
pub(crate) struct Session {
    mode: Mode,
    active: AtomicBool,
    opened: Arc<RwLock<BTreeSet<String>>>,
}

impl Session {
    pub(crate) fn prepare(&mut self, mode: Mode, messages: &[Message]) {
        self.mode = mode;
        let mut pending = BTreeMap::new();
        let mut opened = BTreeSet::new();
        let mut searched = false;
        for (role, block) in messages
            .iter()
            .flat_map(|message| message.blocks.iter().map(|block| (message.role, block)))
        {
            match (role, block) {
                (Role::Assistant, Block::ToolCall { id, name, .. })
                    if name == NAME || super::tool_server(name).is_some() =>
                {
                    pending.insert(id, name.as_str());
                }
                (
                    Role::User,
                    Block::ToolResult {
                        call_id,
                        content,
                        is_error,
                        ..
                    },
                ) => match pending.remove(call_id).filter(|_| !is_error) {
                    Some(NAME) => {
                        let found = ToolSearchCatalog::matched_names(content);
                        searched |= !found.is_empty();
                        opened.extend(found);
                    }
                    Some(name) => {
                        opened.insert(name.to_owned());
                    }
                    None => {}
                },
                _ => {}
            }
        }
        if messages.is_empty() {
            self.active.store(false, Ordering::Relaxed);
        } else if searched {
            self.active.store(true, Ordering::Relaxed);
        }
        *self.opened.write().expect("loaded MCP tools") = opened;
    }

    pub(crate) fn resolve_missing_tool<'a>(
        &self,
        connections: &Connections,
        name: &'a str,
        replaying: bool,
    ) -> Option<ToolResolution<'a>> {
        if replaying || self.opened.read().expect("loaded MCP tools").contains(name) {
            connections.resolve_model_tool(name)
        } else {
            None
        }
    }

    pub(crate) fn request_tools(&self, connections: &Connections) -> Vec<Box<dyn Tool>> {
        let pending = connections.pending_servers();
        let (candidates, mut tools) = connections.model_inventory();
        let defer = connections.permits_discovery_tool(NAME)
            && match self.mode {
                Mode::Eager => false,
                Mode::Deferred => true,
                Mode::Threshold(bytes) => {
                    let reached = self.active.load(Ordering::Relaxed)
                        || candidates
                            .iter()
                            .filter(|candidate| !candidate.upfront)
                            .map(|candidate| {
                                let spec = candidate.tool.spec();
                                spec.name.len()
                                    + spec.description.len()
                                    + spec.input_schema.to_string().len()
                            })
                            .sum::<usize>()
                            >= bytes;
                    if reached {
                        self.active.store(true, Ordering::Relaxed);
                    }
                    reached
                }
            };
        let opened = self.opened.read().expect("loaded MCP tools");
        let mut definitions = Vec::new();
        for candidate in candidates {
            let spec = candidate.tool.spec();
            let via_search = defer && !candidate.upfront && opened.contains(&spec.name);
            let include = !defer || candidate.upfront || via_search;
            if defer && !candidate.upfront {
                definitions.push(spec);
            }
            if include {
                tools.push(connections.cap_tool_description(candidate.tool, via_search));
            }
        }
        let mut failures = String::new();
        if defer {
            connections.describe_failed_servers(&mut failures);
        }
        if defer && (!definitions.is_empty() || !pending.is_empty() || !failures.is_empty()) {
            definitions.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            tools.push(Box::new(Search {
                connections: connections.clone(),
                opened: self.opened.clone(),
                definitions,
                pending,
                failures,
            }));
        } else if !pending.is_empty() && connections.permits_discovery_tool(WAIT_NAME) {
            tools.push(Box::new(WaitForServers {
                connections: connections.clone(),
                pending,
            }));
        }
        tools.sort_by_cached_key(|tool| tool.spec().name);
        tools
    }
}

pub(super) struct Candidate {
    pub tool: Box<dyn Tool>,
    pub upfront: bool,
}

#[cfg(test)]
mod tests;
