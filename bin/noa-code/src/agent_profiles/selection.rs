use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use noa_code_agent::{SessionAgent, SharedTool};
use noa_code_core::Tool;
use noa_code_tools::{AgentDefinition, AgentSource, valid_agent_name};
use serde_json::Value;

use crate::tool_selection::Selection;
use crate::{settings, tui};

use super::catalog::Definitions;

pub(crate) fn builtins_disabled(print: bool) -> bool {
    print
        && std::env::var_os("CLAUDE_AGENT_SDK_DISABLE_BUILTIN_AGENTS")
            .is_some_and(|value| value == "1")
}

pub(crate) fn from_flag(
    value: Option<&OsStr>,
    interactive: bool,
) -> Result<BTreeMap<String, AgentDefinition>, String> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let bytes = match value.to_str().map(str::trim) {
        Some(json) if json.starts_with(['{', '[']) => json.as_bytes().to_vec(),
        _ if interactive => return Err("--agents requires inline JSON in interactive mode".into()),
        _ => settings::read_file(Path::new(value), None)
            .map_err(|error| format!("cannot read --agents file {value:?}: {error}"))?,
    };
    let objects: BTreeMap<String, Value> = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Invalid --agents configuration: {error}"))?;
    objects
        .into_iter()
        .map(|(name, value)| {
            let error = |message: &str| {
                format!(
                    "Invalid --agents configuration for {:?}: {message}",
                    tui::safe_text(&name)
                )
            };
            if !valid_agent_name(&name) {
                return Err(error("invalid agent name"));
            }
            let definition: AgentDefinition =
                serde_json::from_value(value).map_err(|problem| error(&problem.to_string()))?;
            definition.validate().map_err(error)?;
            Ok((name, definition))
        })
        .collect()
}

pub(crate) fn select(
    requested: Option<&str>,
    saved: Option<&SessionAgent>,
    continuing: bool,
    configured: Option<&str>,
    definitions: &BTreeMap<String, AgentDefinition>,
) -> Result<(Option<SessionAgent>, Option<AgentDefinition>), String> {
    if continuing {
        if let Some(requested) = requested
            && saved.is_none_or(|agent| {
                requested != agent.name
                    && !find(definitions, requested).is_some_and(|(name, _)| name == &agent.name)
            })
        {
            return Err("cannot change the agent of a saved conversation; use --handoff for a fresh context".into());
        }
        return Ok((saved.cloned(), None));
    }
    let Some(name) = requested.or(configured) else {
        return Ok((None, None));
    };
    let (name, definition) = find(definitions, name).ok_or_else(|| {
        format!(
            "--agent {:?} not found. Available agents: {}",
            tui::safe_text(name),
            definitions
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    Ok((
        Some(session_agent(name, definition)),
        Some(definition.clone()),
    ))
}

pub(crate) fn dispatch_agent<'a>(
    prompt: &str,
    directory_mention: Option<&str>,
    definitions: &'a Definitions,
) -> Option<&'a str> {
    let (first, _) = tui::split_command(prompt);
    (!first.starts_with('@'))
        .then(|| custom_dispatch_agent(first, definitions))
        .flatten()
        .or_else(|| {
            dispatch_mentions(prompt)
                .filter(|mention| directory_mention != Some(*mention))
                .flat_map(mention_names)
                .find_map(|name| custom_dispatch_agent(name, definitions))
        })
}

pub(crate) fn custom_dispatch_agent<'a>(
    name: &str,
    definitions: &'a Definitions,
) -> Option<&'a str> {
    find(definitions, name)
        .filter(|(_, agent)| agent.source != AgentSource::Builtin)
        .map(|(name, _)| name.as_str())
}

pub(crate) fn dispatch_mentions(prompt: &str) -> impl Iterator<Item = &str> {
    prompt.split_whitespace().filter_map(dispatch_mention)
}

pub(crate) fn dispatch_mention(word: &str) -> Option<&str> {
    word.trim_start_matches(['(', '[', '{', '"', '\'', '`'])
        .strip_prefix('@')
}

pub(crate) fn mention_names(mention: &str) -> impl Iterator<Item = &str> {
    let trimmed =
        mention.trim_end_matches([')', ']', '}', '"', '\'', '`', '.', ',', '!', '?', ';', ':']);
    std::iter::once(mention).chain((trimmed != mention).then_some(trimmed))
}

pub(super) fn find<'a>(
    definitions: &'a Definitions,
    name: &str,
) -> Option<(&'a String, &'a AgentDefinition)> {
    if let Some(exact) = definitions.get_key_value(name) {
        return Some(exact);
    }
    let mut matches = definitions.iter().filter(|(key, agent)| {
        agent.source == AgentSource::Plugin
            && key.rsplit_once(':').is_some_and(|(_, local)| local == name)
    });
    let found = matches.next();
    found.filter(|_| matches.next().is_none())
}

pub(super) fn session_agent(name: &str, definition: &AgentDefinition) -> SessionAgent {
    SessionAgent {
        name: name.into(),
        tools: definition.tools.clone(),
        disallowed_tools: definition.disallowed_tools.clone(),
    }
}

pub(crate) fn add_memory_tools(agent: &mut SessionAgent) {
    if let Some(tools) = &mut agent.tools {
        for tool in ["Read", "Write", "Edit"] {
            if !tools.iter().any(|name| name.eq_ignore_ascii_case(tool)) {
                tools.push(tool.into());
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct MainAgentTools(Vec<(usize, Box<dyn Tool>)>);

impl MainAgentTools {
    pub(crate) fn apply(
        &mut self,
        tools: &mut Vec<Box<dyn Tool>>,
        agent: Option<&SessionAgent>,
    ) -> Result<Option<Box<Selection>>, String> {
        let selection = agent
            .map(|agent| {
                let mut selection = Selection::defaults();
                selection.restrict(agent)?;
                Ok::<_, String>(Box::new(selection))
            })
            .transpose()?;
        for (index, tool) in self.0.drain(..) {
            tools.insert(index, tool);
        }
        if let Some(selection) = &selection {
            for (index, tool) in std::mem::take(tools).into_iter().enumerate() {
                if selection.permits(&tool.spec().name) {
                    tools.push(tool);
                } else {
                    let tool = if tool.shared_tool().is_some() {
                        tool
                    } else {
                        Box::new(SharedTool::from(tool))
                    };
                    self.0.push((index, tool));
                }
            }
        }
        Ok(selection)
    }
}
