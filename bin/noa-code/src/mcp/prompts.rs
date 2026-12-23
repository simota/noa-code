use std::io;

use noa_code_tools::mcp;
use serde_json::{Value, json};

use super::server_names::split_server_reference;
use super::{Connections, TOOL_CONNECTION_WAIT};

pub(crate) struct ResolvedPrompt {
    source: PromptSource,
    pub(crate) command: String,
    pub(crate) arguments: String,
}

enum PromptSource {
    Prompt(mcp::Prompt),
    Skill(mcp::Skill, mcp::HeldSkills),
}

impl ResolvedPrompt {
    pub(crate) fn kind(&self) -> &'static str {
        match self.source {
            PromptSource::Prompt(_) => "mcp_prompt",
            PromptSource::Skill(..) => "slash_command",
        }
    }

    pub(crate) async fn expand(self, task: &mut crate::tui::Task) -> io::Result<()> {
        let blocks = match self.source {
            PromptSource::Prompt(prompt) => prompt.get(&self.arguments).await?,
            PromptSource::Skill(skill, held) => {
                let body = skill.load(&held).await?;
                vec![noa_code_core::Block::Text(format!(
                    "MCP skill /{}\n\n{body}\n\nArguments: {}",
                    self.command, self.arguments
                ))]
            }
        };
        task.use_mcp_prompt(blocks);
        Ok(())
    }
}

impl Connections {
    pub fn prompt_commands(&self) -> Vec<String> {
        self.map_prompt_commands(|name, _| name)
    }

    pub(crate) fn skill_commands(&self) -> Vec<(String, String)> {
        let Some(policy) = &self.policy else {
            return Vec::new();
        };
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .flat_map(|(name, server)| {
                server
                    .skills()
                    .into_iter()
                    .filter(|skill| skill.user_invocable())
                    .filter_map(move |skill| {
                        let name = format!("{name}:{}", skill.name);
                        skill
                            .permitted(&policy.rules, &name, "")
                            .then_some((name, skill.description))
                    })
            })
            .collect()
    }

    pub(crate) fn prompt_command_descriptions(&self) -> Vec<(String, String)> {
        self.map_prompt_commands(|name, prompt| {
            let description = prompt
                .description
                .as_deref()
                .filter(|text| !text.trim().is_empty())
                .unwrap_or("MCP prompt");
            (name, description.to_owned())
        })
    }

    fn map_prompt_commands<T>(&self, map: impl Fn(String, &mcp::Prompt) -> T) -> Vec<T> {
        let Some(policy) = &self.policy else {
            return Vec::new();
        };
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .flat_map(|(name, server)| {
                let name = server.definition.label(name);
                let map = &map;
                server
                    .prompts(policy)
                    .into_iter()
                    .map(move |prompt| map(format!("{name}:{}", prompt.name), &prompt))
            })
            .collect()
    }

    pub(crate) fn sdk_prompt_commands(&self) -> Vec<Value> {
        let Some(policy) = &self.policy else {
            return Vec::new();
        };
        self.inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .flat_map(|(server, entry)| {
                entry.prompts(policy).into_iter().map(move |prompt| {
                let name = format!("mcp__{server}__{}", prompt.name);
                json!({"name":name,"description":prompt.description.as_deref().unwrap_or_default(),
                    "argumentHint":prompt.argument_hint()})
            })
            })
            .collect()
    }

    pub(crate) fn inventory_changed(&self) -> tokio::sync::futures::OwnedNotified {
        self.changes.clone().notified_owned()
    }

    pub async fn expand_prompt(&self, task: &mut crate::tui::Task) -> io::Result<()> {
        if let Some(prompt) = self.resolve_prompt(task, task.has_expanded_skill()).await? {
            prompt.expand(task).await?;
        }
        Ok(())
    }

    pub(crate) async fn resolve_prompt(
        &self,
        task: &crate::tui::Task,
        local_skill: bool,
    ) -> io::Result<Option<ResolvedPrompt>> {
        let bound_mcp = task.bound_command == Some(crate::print_input::BoundCommand::Mcp);
        if task.bound_command.is_some() && !bound_mcp {
            return Ok(None);
        }
        if task.has_attachments() {
            return Ok(None);
        }
        let (command, arguments) = crate::tui::split_command(&task.text);
        let Some(command) = command.strip_prefix('/') else {
            return Ok(None);
        };
        let qualified = command.strip_prefix("mcp__");
        let components = qualified.map_or_else(
            || split_server_reference(command),
            |command| command.split_once("__"),
        );
        let server = if let Some((name, prompt)) = components {
            self.wait_for_connections(TOOL_CONNECTION_WAIT, |registered, entry| {
                entry.cached.is_none()
                    && (registered == name || entry.definition.label(registered) == name)
            })
            .await;
            self.entry_for_use(name, TOOL_CONNECTION_WAIT)
                .await
                .map(|server| (server, name, prompt))
        } else {
            None
        };
        if let Some((server, server_name, name)) = server {
            if !bound_mcp
                && qualified.is_none()
                && let Some(policy) = &self.policy
            {
                let skill = if mcp::valid_skill_uri(name)
                    && let Some(control) = server
                        .control
                        .as_ref()
                        .filter(|control| control.supports_skill_uri())
                {
                    if local_skill {
                        return Ok(None);
                    }
                    Some(
                        control
                            .skill_by_uri(name, &policy.rules, command, arguments)
                            .await?,
                    )
                } else {
                    server
                        .skills()
                        .into_iter()
                        .find(|skill| skill.name == name && skill.user_invocable())
                };
                if let Some(skill) = skill {
                    if local_skill {
                        return Ok(None);
                    }
                    if !skill.user_invocable()
                        || !skill.permitted(&policy.rules, command, arguments)
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            format!("MCP skill /{command} is denied by permissions"),
                        ));
                    }
                    return Ok(Some(ResolvedPrompt {
                        source: PromptSource::Skill(skill, self.held_skills.clone()),
                        command: command.to_owned(),
                        arguments: arguments.to_owned(),
                    }));
                }
            }
            if let Some(policy) = &self.policy
                && let Some(prompt) = server
                    .prompts(policy)
                    .into_iter()
                    .find(|prompt| prompt.name == name)
            {
                return Ok(Some(ResolvedPrompt {
                    command: format!("{}:{name}", server.definition.label(server_name)),
                    source: PromptSource::Prompt(prompt),
                    arguments: arguments.to_owned(),
                }));
            }
        } else if qualified.is_none() && !bound_mcp {
            return Ok(None);
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("Unknown or unavailable MCP prompt: /{command}"),
        ))
    }
}
