use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{Agent, SessionConfig};
use noa_code_core::ToolContext;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::agent_profiles::ConversationForks;
use crate::agent_profiles::Followups;
use crate::code_mode::CodeModeState;
use crate::mcp::Connections;
use crate::prompt_options::{PromptOptions, append_prompt};
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::runtime::Terminal;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::shutdown::Recording;
use crate::{
    agent_profiles, code_mode, mcp, model_controls, output_styles, permission_controls,
    print_input, runtime, sessions, settings, tui,
};

pub(super) struct AgentStart {
    pub(super) forks: ConversationForks,
    pub(super) agent: Agent,
    pub(super) clears_on_start: bool,
    pub(super) state: ConversationState,
}

pub(super) struct AgentContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) agent_names: BTreeSet<String>,
    pub(super) api: &'a Api,
    pub(super) cli: &'a LaunchCli,
    pub(super) code_mode_state: &'a CodeModeState,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) file_instructions: Option<Arc<noa_code_agent::FileInstructionLookup>>,
    pub(super) max_turns: usize,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model_controls: &'a model_controls::Controls<'a>,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) prompt_options: &'a Arc<PromptOptions>,
    pub(super) provider: Backend,
    pub(super) recording: &'a Recording,
    pub(super) routing_state: ConversationState,
    pub(super) saved_code_mode: Option<bool>,
    pub(super) sdk_turn_init: bool,
    pub(super) session: Option<noa_code_agent::Session>,
    pub(super) session_config: &'a SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) subagent_followups: &'a Followups,
    pub(super) system: String,
    pub(super) task: &'a Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) tools: Vec<Box<dyn noa_code_core::Tool>>,
    pub(super) unrecorded_new_prompt: bool,
    pub(super) use_routing: bool,
}

pub(super) fn build_agent(context: AgentContext<'_>) -> Result<AgentStart, ExitCode> {
    let AgentContext {
        options,
        agent_names,
        api,
        cli,
        code_mode_state,
        cwd,
        directories,
        file_instructions,
        max_turns,
        mcp_connections,
        model_controls,
        permission_controls,
        permission_rules,
        prompt_options,
        provider,
        recording,
        routing_state,
        saved_code_mode,
        sdk_turn_init,
        session,
        session_config,
        settings,
        stream,
        styles,
        subagent_followups,
        system,
        task,
        terminal,
        mut tools,
        unrecorded_new_prompt,
        use_routing,
    } = context;
    let LaunchOptions {
        bare,
        explorer,
        interactive,
        slash_commands,
        streamed_input,
        ..
    } = *options;
    let (client, fallback) = model_controls.clients(provider, api, session_config);
    let forks = agent_profiles::ConversationForks::new(
        settings,
        interactive && slash_commands,
        &mut tools,
        recording.clone(),
        subagent_followups,
    );
    let use_simple_prompt = !bare && settings.simple_system_prompt(&session_config.model);
    let mut system = system;
    if code_mode_state.is_active() && !explorer {
        append_prompt(&mut system, code_mode::SYSTEM_PROMPT_APPENDIX);
    }
    if !explorer
        && !bare
        && prompt_options.replacement.0.is_none()
        && prompt_options.replacement.1.is_none()
    {
        let mut update = directories
            .system_update
            .write()
            .expect("system prompt update");
        update.abbreviate_tool_descriptions = use_simple_prompt;
        let replacement_base = if use_simple_prompt
            && system.starts_with(noa_code_agent::HARNESS_PROMPT)
        {
            Some((
                noa_code_agent::HARNESS_PROMPT,
                noa_code_agent::SIMPLE_HARNESS_PROMPT,
            ))
        } else if !use_simple_prompt && system.starts_with(noa_code_agent::SIMPLE_HARNESS_PROMPT) {
            Some((
                noa_code_agent::SIMPLE_HARNESS_PROMPT,
                noa_code_agent::HARNESS_PROMPT,
            ))
        } else {
            None
        };
        if let Some((from, to)) = replacement_base {
            let delta = to.len() as isize - from.len() as isize;
            system.replace_range(..from.len(), to);
            update.range = ((update.range.start as isize + delta).max(0) as usize)
                ..((update.range.end as isize + delta).max(0) as usize);
            if update.main_agent_prefix.is_none() {
                update.main_agent_prefix = Some(to.to_owned());
            }
        }
    }
    let agent = Agent {
        client,
        fallback,
        tools,
        system,
        system_update: directories.system_update.clone(),
        file_instructions,
        cx: ToolContext { cwd: cwd.clone() },
        additional_directories: permission_rules.additional_directories(),
        max_turns,
        retry: runtime::retry(),
    };
    terminal.mcp_search.prepare(
        mcp::search::Mode::for_model(settings, provider, &session_config.model),
        session
            .as_ref()
            .map_or(&[], |saved| saved.messages.as_slice()),
    );
    let clears_on_start = streamed_input
        && slash_commands
        && task.as_ref().is_some_and(|task| {
            !task.has_attachments() && tui::clear_command(&task.text).is_some()
        });
    if let Some(output) = &mut terminal.structured_output {
        if cli.background_input.is_none() {
            output.enable_subagent_output();
        }
        output.set_fast_mode_status(model_controls.fast_mode_status(provider));
        if stream
            .as_ref()
            .is_some_and(|stream| stream.main_agent().is_some())
        {
            output.set_agents(
                session_config
                    .agent
                    .as_ref()
                    .map(|agent| agent.name.clone()),
                agent_names.into_iter().collect(),
            );
        }
        output.set_output_style(styles.apply_live_settings());
        let mcp_tools = terminal.mcp_search.request_tools(mcp_connections);
        let base_model = settings.request_model(provider, &session_config.model, false);
        let (servers, errors) = mcp_connections.metadata();
        output.set_mcp_servers(servers, errors);
        if slash_commands {
            output.set_mcp_commands(mcp_connections.prompt_commands());
        }
        if sdk_turn_init || clears_on_start {
            output.set_model(&base_model);
        } else {
            output.set_connection_info(provider.sdk_connection_info(settings, Some(api)));
            output.init(
                cwd,
                &base_model,
                permission_controls.name(),
                agent
                    .tools
                    .iter()
                    .chain(&mcp_tools)
                    .filter(|tool| tool.available())
                    .map(|tool| tool.spec().name)
                    .collect(),
                streamed_input,
                &permission_rules.additional_directories(),
            );
        }
    }

    let state = if session.is_none() && (use_routing || cli.eval_history.is_some()) {
        routing_state
    } else {
        let mut state =
            sessions::ConversationState::with_prompt_state(session, unrecorded_new_prompt);
        if saved_code_mode.is_none() {
            state.journal.set_code_mode(code_mode_state.is_active());
        }
        state.visited_transcripts = routing_state.visited_transcripts;
        state.route = routing_state.route;
        state.persistence_disabled = routing_state.persistence_disabled;
        if let Some(color) = routing_state.journal.context().color.as_deref()
            && let Err(error) = state.journal.set_color(Some(color))
        {
            return Err(fail(&format!("cannot save session color: {error}")));
        }
        state
    };
    if let Err(error) = directories.bind_workspace_directory_history(&state.journal) {
        return Err(fail(&format!(
            "cannot save working directories for session search: {error}"
        )));
    }
    terminal.restore_advisor_pairing(state.journal.context());
    Ok(AgentStart {
        forks,
        agent,
        clears_on_start,
        state,
    })
}
