use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use noa_code_core::{Block, Message, Role, Tool, ToolSearchCatalog, ToolSpec};
use noa_code_tools::{PermissionMode, mcp};

use super::{Connections, truncate_chars};

impl Connections {
    pub(super) fn collect_instructions(
        &self,
        tools: &BTreeSet<&str>,
        foreground: bool,
        result: &mut BTreeMap<String, Option<Block>>,
    ) {
        let Some(policy) = &self.policy else { return };
        if policy.mode == PermissionMode::ReadOnly {
            return;
        }
        let inventory = self.inventory.read().expect("MCP servers");
        for (name, entry) in &inventory.entries {
            let Some(control) = entry.control.as_ref().filter(|control| !control.closed()) else {
                continue;
            };
            let server = format!("mcp__{name}");
            if result.contains_key(name)
                || policy.selection.denies(&server)
                || !policy.rules.permits_mcp_tool(&server)
            {
                continue;
            }
            let instructions = control.instructions();
            let channel = foreground && instructions.as_ref().is_some_and(|(_, channel)| *channel);
            let prefix = mcp::qualified_name(name, "");
            let has_tool = || {
                tools.iter().any(|tool| {
                    (tool.starts_with(&prefix) || entry.definition.sdk() && policy.sdk_no_prefix)
                        && entry
                            .host_tool(tool, policy)
                            .is_some_and(|tool| tool.available() && tool.visible_to("model"))
                })
            };
            let has_resources = || {
                tools.contains(mcp::READ_RESOURCE)
                    && !policy
                        .selection
                        .denies(&mcp::qualified_name(name, "resources"))
                    && control
                        .resources()
                        .is_some_and(|resources| resources.permits_attachment(&policy.rules))
            };
            if channel
                || has_tool()
                || has_resources()
                || (tools.contains("Skill") && control.supports_skill_uri())
                || (foreground && !entry.prompts(policy).is_empty())
            {
                let block = instructions.map(|(text, _)| {
                    let source =
                        noa_code_core::markup::escape_attribute(entry.definition.label(name));
                    let tag = if channel {
                        "channel-instructions"
                    } else {
                        "mcp-server-instructions"
                    };
                    let limited = truncate_chars(&text, policy.upfront_description_limit());
                    Block::ModelContext(format!(
                        "<{tag} source=\"{source}\">\n{}\n</{tag}>",
                        noa_code_core::markup::escape_attribute(&limited)
                    ))
                });
                result.insert(name.clone(), block);
            }
        }
    }
}

pub(crate) fn project_instructions<'a, 'b>(
    mut messages: Cow<'a, [Message]>,
    tools: &[ToolSpec],
    catalog: Option<ToolSearchCatalog<'_>>,
    connections: impl IntoIterator<Item = &'b Connections>,
    foreground: bool,
) -> Cow<'a, [Message]> {
    let names = tools
        .iter()
        .chain(catalog.into_iter().flat_map(|catalog| catalog.definitions))
        .map(|tool| tool.name.as_str())
        .collect();
    let mut instructions = BTreeMap::new();
    for connections in connections {
        connections.collect_instructions(&names, foreground, &mut instructions);
    }
    let previous_channel_instructions = |block: &Block| {
        matches!(block, Block::ModelContext(text)
            if text.starts_with("<channel-instructions source=\"") && text.ends_with("</channel-instructions>"))
    };
    if messages
        .iter()
        .flat_map(|message| &message.blocks)
        .any(previous_channel_instructions)
    {
        for message in messages.to_mut() {
            message
                .blocks
                .retain(|block| !previous_channel_instructions(block));
        }
    }
    let mut instructions = instructions.into_values().flatten().peekable();
    if instructions.peek().is_some()
        && let Some(index) = messages
            .iter()
            .position(|message| message.role == Role::User)
    {
        let blocks = &mut messages.to_mut()[index].blocks;
        let first_non_result = blocks
            .iter()
            .take_while(|block| matches!(block, Block::ToolResult { .. }))
            .count();
        blocks.splice(first_non_result..first_non_result, instructions);
    }
    messages
}
