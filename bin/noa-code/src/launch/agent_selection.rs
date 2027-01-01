use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::CONVERSATION_CLOSED;

use super::arguments::{LaunchArguments, LaunchOptions};
use super::initial_prompt::InitialPrompt;
use super::options::LaunchCli;
use super::session_opening::SessionOpening;
use crate::prompt_input::startup_task;
use crate::run_exit::fail;
use crate::settings::managed::Customization;
use crate::{agent_profiles, background_sessions, mcp, settings, tool_selection, tui};

pub(super) struct AgentCatalog {
    pub(super) agent_catalog: Arc<agent_profiles::Catalog>,
    pub(super) definitions: Arc<agent_profiles::Definitions>,
    pub(super) active_agent: Option<noa_code_tools::AgentDefinition>,
}

pub(super) struct AgentSelection {
    pub(super) agent_names: std::collections::BTreeSet<String>,
    pub(super) session_agent: Option<noa_code_agent::SessionAgent>,
    pub(super) profile_memory: Option<noa_code_tools::memory::MemoryDirectory>,
    pub(super) prompt_supplied: bool,
    pub(super) task: Option<tui::Task>,
}

pub(super) struct AgentContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) arguments: &'a mut LaunchArguments,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) opening: &'a SessionOpening,
    pub(super) settings: &'a settings::Settings,
    pub(super) advisor_enabled: bool,
    pub(super) added_directories: &'a [PathBuf],
    pub(super) plugins: &'a Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) tool_selection: &'a mut tool_selection::Selection,
    pub(super) prompt: &'a mut InitialPrompt,
}

pub(super) fn select_agent(
    context: AgentContext<'_>,
) -> Result<(AgentCatalog, AgentSelection), ExitCode> {
    let AgentContext {
        options,
        arguments,
        cli,
        opening,
        settings,
        advisor_enabled,
        added_directories,
        plugins,
        tool_selection,
        prompt,
    } = context;
    let LaunchOptions {
        explorer,
        bare,
        safe_mode,
        restricted,
        ref claude_config,
        instruction_sources,
        print,
        interactive,
        slash_commands,
        ref requested_agent,
        handoff,
        streamed_input,
        trust_project_instructions,
        ..
    } = *options;
    let SessionOpening {
        ref cwd,
        closed_at_start,
        ..
    } = *opening;
    let saved_config = opening.original_config.as_ref();
    let permission_rules = &settings.permissions;
    let terminal_argument = prompt.terminal_argument;
    let allow_plain_agents =
        !explorer && !bare && !safe_mode && !settings.managed_plugins.locks(Customization::Agents);
    let agent_catalog = Arc::new(
        agent_profiles::Catalog::new(
            cwd.clone(),
            claude_config
                .clone()
                .filter(|_| allow_plain_agents && instruction_sources.user),
            allow_plain_agents && instruction_sources.project,
            std::mem::take(&mut arguments.explicit_agents),
            !explorer && !agent_profiles::builtins_disabled(print || !interactive),
            !explorer && slash_commands,
            permission_rules.clone(),
        )
        .with_explore_plan_disabled(settings.disable_explore_plan_agents())
        .with_workspace_hook_trust(
            (!bare && !safe_mode && !restricted)
                .then(|| mcp::global_config(claude_config.as_deref()))
                .flatten()
                .as_deref(),
        )
        .with_plugins(plugins),
    );
    let definitions = agent_catalog.refresh(added_directories);
    let dispatch_prompt = cli.agent_view_prompt.take();
    let directory_mention = cli.agent_view_dispatch.as_ref().and_then(Option::as_deref);
    let requested_agent = dispatch_prompt
        .as_deref()
        .and_then(|prompt| agent_profiles::dispatch_agent(prompt, directory_mention, &definitions))
        .or(requested_agent.as_deref());
    let mut agent_names = definitions
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    let (mut session_agent, active_agent) = match agent_profiles::select(
        requested_agent.filter(|_| !safe_mode),
        saved_config
            .and_then(|config| config.agent.as_ref())
            .filter(|_| !safe_mode && !restricted),
        saved_config.is_some() && !handoff && !safe_mode && !restricted,
        settings
            .agent()
            .filter(|_| !explorer && !bare && !safe_mode),
        &definitions,
    ) {
        Ok(selected) => selected,
        Err(error) => return Err(fail(&error)),
    };
    if let Err(error) = background_sessions::record_main_agent(
        cli.background_input.as_deref(),
        session_agent.as_ref().map(|agent| agent.name.as_str()),
    ) {
        return Err(fail(&format!(
            "cannot record the background agent: {error}"
        )));
    }
    let profile_memory = session_agent.as_ref().and_then(|agent| {
        let definition = definitions.get(&agent.name)?;
        settings::memory::configured_enabled(settings)
            .then(|| agent_catalog.profile_memory(cwd, &agent.name, definition))
            .flatten()
    });
    if let Some(agent) = &mut session_agent {
        if profile_memory.is_some() {
            agent_profiles::add_memory_tools(agent);
        }
        agent_names.insert(agent.name.clone());
        let restriction = if streamed_input {
            tool_selection.clone().restrict(agent)
        } else {
            tool_selection.restrict(agent)
        };
        if let Err(error) = restriction {
            return Err(fail(&error));
        }
    }
    let piped = prompt.piped.take();
    let positional = prompt.positional.take();
    let prompt_supplied = piped.is_some() || positional.is_some();
    let mut task = if !streamed_input
        && let Some(agent) = &active_agent
        && (requested_agent.is_some()
            || trust_project_instructions
            || agent.source != noa_code_tools::AgentSource::Workspace
                && !settings.agent_from_workspace)
        && let Some(initial) = agent
            .initial_prompt
            .as_deref()
            .filter(|initial| !initial.trim().is_empty())
    {
        Some(startup_task(
            initial,
            positional.as_deref(),
            piped.as_deref(),
        ))
    } else {
        match (piped, positional) {
            (Some(mut piped), Some(positional)) => {
                piped.push_str("\n\n");
                piped.push_str(&positional);
                Some(piped)
            }
            (Some(text), None) | (None, Some(text)) => Some(text),
            (None, None) => None,
        }
        .map(if terminal_argument {
            tui::Task::from_terminal
        } else {
            tui::Task::from_user
        })
    };
    if closed_at_start && let Some(prompt) = task.as_ref() {
        let text = prompt.text.trim();
        let (command, args) = text.split_once(' ').unwrap_or((text, ""));
        match command {
            _ if tui::leaves_closed_conversation(command) => {}
            "/exit" | "/quit" if args.is_empty() => return Err(ExitCode::SUCCESS),
            "/help" => {
                println!("{}", tui::command_help(args, advisor_enabled));
                task = None;
            }
            _ => {
                println!("{CONVERSATION_CLOSED}");
                task = None;
            }
        }
    }
    Ok((
        AgentCatalog {
            agent_catalog,
            definitions,
            active_agent,
        },
        AgentSelection {
            agent_names,
            session_agent,
            profile_memory,
            prompt_supplied,
            task,
        },
    ))
}
