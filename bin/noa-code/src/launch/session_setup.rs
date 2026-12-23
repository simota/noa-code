use std::io::{self};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::{EndConversation, SessionConfig, SessionResume, system_prompt};

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::agent_profiles::SkillRunner;
use crate::background_tasks::Tasks;
use crate::code_mode::CodeModeState;
use crate::launch_model::HANDOFF_DEFAULT_TASK;
use crate::plugin_reload::PluginReload;
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::workflows::runtime::WorkflowRegistry;
use crate::{
    code_mode, consents, model_controls, permission_controls, settings, tool_selection, tui,
    workflows,
};

pub(super) struct SessionSetup {
    pub(super) record_model: bool,
    pub(super) saved_config_permission_changed: bool,
    pub(super) unrecorded_new_prompt: bool,
    pub(super) session_config: SessionConfig,
    pub(super) end_conversation: Option<EndConversation>,
    pub(super) saved_code_mode: Option<bool>,
    pub(super) code_mode_state: CodeModeState,
    pub(super) workflow_registry: WorkflowRegistry,
    pub(super) session: Option<noa_code_agent::Session>,
}

pub(super) struct SessionSetupContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) api: &'a Api,
    pub(super) background: &'a Tasks,
    pub(super) cli: &'a LaunchCli,
    pub(super) compaction: bool,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) effort: String,
    pub(super) instruct_structured_output: bool,
    pub(super) model: String,
    pub(super) model_controls: &'a model_controls::Controls<'a>,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) plugins: &'a Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) provider: Backend,
    pub(super) recorded_system: String,
    pub(super) routing_state: &'a mut ConversationState,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) session_agent: Option<noa_code_agent::SessionAgent>,
    pub(super) session_path: &'a Option<PathBuf>,
    pub(super) settings: &'a settings::Settings,
    pub(super) skill_runner: &'a Option<SkillRunner>,
    pub(super) start: SessionStart<'a>,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) tools: &'a mut Vec<Box<dyn noa_code_core::Tool>>,
    pub(super) use_routing: bool,
}

pub(super) fn prepare_session(context: SessionSetupContext<'_>) -> Result<SessionSetup, ExitCode> {
    let SessionSetupContext {
        options,
        api,
        background,
        cli,
        compaction,
        cwd,
        directories,
        effort,
        instruct_structured_output,
        model,
        model_controls,
        permission_controls,
        permission_rules,
        plugin_reload,
        plugins,
        provider,
        recorded_system,
        routing_state,
        saved_config,
        session_agent,
        session_path,
        settings,
        skill_runner,
        start,
        task,
        tool_selection,
        tools,
        use_routing,
    } = context;
    let LaunchOptions {
        approve,
        bare,
        explorer,
        handoff,
        interactive,
        interactive_terminal,
        restricted,
        rich,
        ..
    } = *options;
    let record_model = start
        .config()
        .is_some_and(|saved| saved.model != model || saved.effort != effort);
    let saved_config_permission_changed = start
        .config()
        .is_some_and(|saved| saved.permissions != permission_controls.session_name());
    let unrecorded_new_prompt = routing_state.journal.context().system_prompt_unrecorded;
    let recorded_system = if unrecorded_new_prompt && start.config().is_none() {
        system_prompt(cwd)
    } else {
        recorded_system
    };
    let session_config = match saved_config {
        Some(config) => SessionConfig {
            cwd: cwd.clone(),
            model,
            effort,
            system: recorded_system,
            agent: session_agent,
            permissions: permission_controls.session_name().into(),
            ..config.clone()
        },
        None => SessionConfig {
            cwd: cwd.clone(),
            provider: provider.name().into(),
            model,
            effort,
            permissions: permission_controls.session_name().into(),
            compaction,
            system: recorded_system,
            agent: session_agent,
        },
    };
    if handoff && !interactive && task.is_none() {
        *task = Some(tui::Task::new(HANDOFF_DEFAULT_TASK.into()));
    }
    if instruct_structured_output {
        directories.system_update.write().expect("system prompt update").request_appendix =
            "Submit the final answer using StructuredOutput after completing the task and any required verification.".into();
    }
    let end_conversation = (interactive_terminal
        && provider == Backend::Anthropic
        && api.base.trim_end_matches('/') == noa_code_anthropic::DEFAULT_BASE_URL
        && !explorer
        && !bare)
        .then(EndConversation::default);
    if let Some(tool) = &end_conversation {
        tools.push(Box::new(tool.clone()));
    }
    let saved_code_mode = start
        .continuing_snapshot()
        .map(|saved| saved.context.code_mode);
    let requested_code_mode = settings.code_mode_request();
    let evaluated_code_mode = code_mode::evaluate_availability(
        requested_code_mode,
        &code_mode::AvailabilityContext {
            backend: provider,
            model: &session_config.model,
            interactive_terminal,
            background_worker: cli.background_input.is_some(),
            gateway: api.uses_llm_gateway(),
            api_key_helper_or_custom_auth: settings.code_mode_has_api_key_helper_or_custom_auth(),
            restricted,
            selection: tool_selection,
            rules: permission_rules,
        },
    );
    let code_mode_state = match saved_code_mode {
        Some(was_code_mode) => {
            match code_mode::check_resume_compatibility(was_code_mode, &evaluated_code_mode) {
                Ok(state) => state,
                Err(error) => return Err(fail(&error)),
            }
        }
        None => {
            let consents = consents::path();
            code_mode::confirm_first_session(
                evaluated_code_mode,
                consents::given(consents.as_deref(), consents::CODE_MODE),
                || tui::confirm_code_mode(rich),
                || {
                    consents.as_deref().map_or_else(
                        || Err(io::Error::other("No noa-code state directory")),
                        |path| consents::record(path, consents::CODE_MODE),
                    )
                },
            )
        }
    };

    let workflow_registry = workflows::runtime::WorkflowRegistry::default();
    if !explorer
        && !settings.workflows_disabled()
        && tool_selection.permits(workflows::runtime::WORKFLOW_TOOL_NAME)
        && permission_rules.permits_tool(workflows::runtime::WORKFLOW_TOOL_NAME)
        && let Some(runner) = skill_runner.clone()
    {
        let (size_guideline, size_guideline_explicit) = settings.workflow_size_guideline();
        let storage_dir = session_path
            .as_ref()
            .and_then(|path| path.parent().map(Path::to_path_buf));
        let workflow_tool = workflows::runtime::WorkflowTool {
            registry: workflow_registry.clone(),
            executor: Arc::new(runner),
            background: background.clone(),
            rules: permission_rules.clone(),
            approve,
            user_config: plugin_reload.config.map(Path::to_path_buf),
            plugins: plugins.to_vec(),
            project_trusted: settings.trusts_project_workflows(),
            consents: consents::path(),
            interactive: interactive_terminal,
            can_read_files: tool_selection.permits("read") && permission_rules.permits_tool("read"),
            storage_dir,
            max_concurrent: settings.workflow_max_concurrent_agents(),
            prefix_stagger: settings.workflow_prefix_stagger(),
            size_guideline,
            size_guideline_explicit,
            ultracode: model_controls.ultracode_active(provider, &session_config.model),
            default_model: session_config.model.clone(),
            default_effort: session_config.effort.clone(),
        };
        tools.push(tool_selection::with_skill_availability(
            tool_selection::with_live_permissions(Box::new(workflow_tool), permission_rules),
        ));
    }

    if code_mode_state.is_active() && !explorer {
        let mut shared_for_repl = Vec::with_capacity(tools.len());
        let mut rebuilt = Vec::with_capacity(tools.len() + 1);
        for tool in std::mem::take(tools) {
            let shared = noa_code_agent::SharedTool::from(tool);
            shared_for_repl.push(shared.clone());
            rebuilt.push(Box::new(shared) as Box<dyn noa_code_core::Tool>);
        }
        let repl_tool =
            code_mode::ReplTool::new(shared_for_repl.into(), permission_rules.clone(), approve);
        rebuilt.push(tool_selection::with_skill_availability(
            tool_selection::with_live_permissions(Box::new(repl_tool), permission_rules),
        ));
        *tools = rebuilt;
    }

    let mut session = match start.activate() {
        Ok(session) => session,
        Err(error) => return Err(fail(&error)),
    };
    if session.is_none()
        && let Some(path) = session_path
    {
        if use_routing && !routing_state.history.0.is_empty() {
            routing_state
                .journal
                .set_code_mode(code_mode_state.is_active());
            if let Err(error) = routing_state.save(path, &session_config) {
                return Err(fail(&format!(
                    "cannot save session {}: {error}",
                    path.display()
                )));
            }
        } else {
            match SessionResume::create_with_session_flags(
                path,
                &session_config,
                unrecorded_new_prompt,
                code_mode_state.is_active(),
            )
            .and_then(SessionResume::activate)
            {
                Ok(created) => session = Some(created),
                Err(e) => {
                    return Err(fail(&format!(
                        "cannot create session {}: {e}",
                        path.display()
                    )));
                }
            }
        }
    }
    Ok(SessionSetup {
        record_model,
        saved_config_permission_changed,
        unrecorded_new_prompt,
        session_config,
        end_conversation,
        saved_code_mode,
        code_mode_state,
        workflow_registry,
        session,
    })
}
