use std::future::Future;
use std::io::{self, Write};
use std::sync::{Arc, RwLock};

use noa_code_agent::SessionAgent;
use noa_code_tools::{AgentDefinition, ContextFiles};
use serde_json::{Map, Value, json};

use super::{BoundCommand, SessionResponse, Stream, UserInput};
use crate::{agent_profiles, mcp};

pub(super) struct CommandCatalog {
    pub(super) session_id: String,
    pub(super) slash_commands: bool,
    pub(super) advisor_enabled: bool,
    pub(super) files: ContextFiles,
    pub(super) revision: u64,
    pub(super) skills: Vec<Value>,
    pub(super) agents: Box<MainAgent>,
    pub(super) published: Vec<Value>,
}

pub(crate) struct MainAgent {
    pub(crate) catalog: Arc<agent_profiles::Catalog>,
    pub(crate) startup_model: String,
    pub(crate) model_pinned: bool,
    pub(crate) default_prompt: Option<String>,
    pub(crate) current: Arc<RwLock<Option<Option<SessionAgent>>>>,
}

pub(super) struct AgentChange {
    pub(super) profile: Option<(SessionAgent, AgentDefinition)>,
    pub(super) model: Option<String>,
    pub(super) reported_model: Option<String>,
}

impl CommandCatalog {
    pub(super) fn refresh_skills(&mut self) {
        let revision = self.files.skill_catalog_revision();
        if self.revision != revision {
            self.revision = revision;
            self.skills = crate::print_output::sdk_skill_commands(&self.files);
        }
    }

    pub(super) fn commands(&self, mcp: &mcp::Connections) -> Vec<Value> {
        crate::print_output::sdk_commands(
            self.slash_commands,
            self.advisor_enabled,
            self.skills.iter().cloned(),
            mcp,
        )
    }
}

impl Stream {
    pub(super) async fn apply_pending_turn_flags(
        &mut self,
        session: &mut impl AsyncFnMut(&Value) -> SessionResponse,
    ) -> io::Result<()> {
        let mut pending_agent = self.pending_agent.take();
        if let Some(model) = pending_agent.as_mut().and_then(|agent| agent.model.take()) {
            match session(&json!({"subtype":"activate_agent_model","model":model})).await {
                SessionResponse::Model(Ok(_)) => {}
                SessionResponse::Model(Err(error)) => {
                    return Err(io::Error::other(error.message));
                }
                SessionResponse::Ack(Err(error)) => return Err(io::Error::other(error)),
                _ => unreachable!("pending agent model response"),
            }
        }
        if let Some(permissions) = self.pending_flag_permissions.take() {
            self.workspace
                .as_ref()
                .expect("configured flag permissions")
                .rules
                .replace_flag_permissions(*permissions);
        }
        if let Some(agent) = pending_agent {
            let workspace = self.workspace.as_ref().expect("SDK agent workspace");
            let agents = &mut self
                .command_catalog
                .as_mut()
                .expect("SDK agent catalog")
                .agents;
            let (agent, hooks, prompt, memory) = match agent.profile {
                Some((mut agent, definition)) => {
                    let memory = workspace
                        .directories
                        .instructions()
                        .filter(|instructions| instructions.memory_configured())
                        .and_then(|_| {
                            agents
                                .catalog
                                .profile_memory(&workspace.cwd, &agent.name, &definition)
                        });
                    if memory.is_some() {
                        agent_profiles::add_memory_tools(&mut agent);
                    }
                    (
                        Some(agent),
                        definition.hooks,
                        Some(definition.prompt),
                        memory,
                    )
                }
                None => (None, Map::new(), None, None),
            };
            workspace
                .directories
                .replace_agent_hooks(&workspace.cwd, hooks);
            workspace.directories.set_profile_memory(memory);
            if let Some(default) = &agents.default_prompt {
                workspace.directories.set_main_agent_prefix(
                    prompt
                        .filter(|prompt| !prompt.trim().is_empty())
                        .unwrap_or_else(|| default.clone()),
                );
            }
            *agents.current.write().expect("SDK main agent") = Some(agent);
        }
        if let Some(hooks) = self.pending_flag_hooks.take() {
            let workspace = self.workspace.as_ref().expect("configured flag hooks");
            workspace
                .directories
                .replace_flag_hooks(&workspace.cwd, hooks);
        }
        Ok(())
    }

    pub(crate) fn configure_commands(
        &mut self,
        session_id: &str,
        files: &ContextFiles,
        slash_commands: bool,
        advisor_enabled: bool,
        agents: MainAgent,
    ) {
        let revision = files.skill_catalog_revision();
        let skills = crate::print_output::sdk_skill_commands(files);
        let published = crate::print_output::sdk_commands(
            slash_commands,
            advisor_enabled,
            skills.iter().cloned(),
            &self.mcp,
        );
        self.command_catalog = Some(CommandCatalog {
            session_id: session_id.into(),
            slash_commands,
            advisor_enabled,
            files: files.clone(),
            revision,
            skills,
            agents: Box::new(agents),
            published,
        });
    }

    pub(super) fn bound_command(&self, input: &UserInput) -> Option<BoundCommand> {
        let catalog = self.command_catalog.as_ref()?;
        if self.background_input.is_none() || !catalog.slash_commands || !input.content.is_string()
        {
            return None;
        }
        if crate::doctor::audit(&input.text).is_some() {
            return Some(BoundCommand::Builtin);
        }
        let name = input.text.strip_prefix('/')?;
        if name.is_empty()
            || name.contains('/')
            || name.contains(|ch: char| ch.is_whitespace() || ch.is_control())
        {
            return None;
        }
        if crate::tui::sdk_builtin_command(name)
            || matches!(
                name,
                "settings" | "reset" | "new" | "color" | "tasks" | "bashes"
            )
            || crate::local_print_notice(&input.text, false).is_some()
        {
            Some(BoundCommand::Builtin)
        } else if self
            .mcp
            .prompt_commands()
            .iter()
            .any(|prompt| prompt == name)
            || self
                .mcp
                .sdk_prompt_commands()
                .iter()
                .any(|prompt| prompt["name"] == name)
        {
            Some(BoundCommand::Mcp)
        } else if crate::tui::skill_command(&input.text).is_some() && catalog.files.user_skill(name)
        {
            Some(BoundCommand::Skill)
        } else {
            None
        }
    }

    pub(super) fn resolve_bound_input(&self, mut input: UserInput) -> Option<UserInput> {
        if input.bound_command.is_some() {
            input.bound_command = Some(self.bound_command(&input)?);
        }
        input.bytes += input.ide_selection.submit(self.ide.as_ref());
        Some(input)
    }

    pub(crate) fn main_agent(&self) -> Option<Option<SessionAgent>> {
        self.command_catalog
            .as_ref()?
            .agents
            .current
            .read()
            .expect("SDK main agent")
            .clone()
    }

    pub(super) fn prepare_agent_change(
        &self,
        requested: Option<&str>,
        explicit_model: bool,
    ) -> Result<AgentChange, String> {
        let agents = &self
            .command_catalog
            .as_ref()
            .ok_or("apply_flag_settings: agent catalog is unavailable")?
            .agents;
        let profile = requested
            .map(|name| agents.catalog.sdk_main_agent(name))
            .transpose()?;
        let model = (!explicit_model && !agents.model_pinned).then(|| {
            profile
                .as_ref()
                .and_then(|(_, definition)| definition.model.as_deref())
                .filter(|model| *model != "inherit")
                .unwrap_or(&agents.startup_model)
                .to_owned()
        });
        Ok(AgentChange {
            profile,
            model,
            reported_model: None,
        })
    }

    pub(super) fn pin_agent_model(&mut self) {
        if let Some(catalog) = &mut self.command_catalog {
            catalog.agents.model_pinned = true;
        }
        if let Some(agent) = &mut self.pending_agent {
            agent.model = None;
            agent.reported_model = None;
        }
    }

    pub(super) fn publish_command_changes(&mut self, writer: &mut impl Write) -> io::Result<()> {
        if let Some(catalog) = &mut self.command_catalog {
            catalog.refresh_skills();
            let commands = catalog.commands(&self.mcp);
            if commands != catalog.published {
                let mut event =
                    json!({"type":"system","subtype":"commands_changed","commands":commands});
                crate::print_output::identify_event(&catalog.session_id, &mut event)?;
                crate::print_output::write_line(writer, &event)?;
                catalog.published = commands;
            }
        }
        Ok(())
    }

    pub(super) fn skill_catalog_changed(&self) -> impl Future<Output = ()> + use<> {
        let change = self
            .command_catalog
            .as_ref()
            .map(|catalog| catalog.files.skill_catalog_changed(catalog.revision));
        async move {
            if let Some(change) = change {
                change.await;
            } else {
                std::future::pending::<()>().await;
            }
        }
    }

    pub(crate) fn set_session_id(&mut self, id: &str) {
        if let Some(catalog) = &mut self.command_catalog {
            id.clone_into(&mut catalog.session_id);
        }
    }
}
