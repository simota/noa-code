use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use noa_code_agent::{SessionAgent, SessionConfig};
use noa_code_tools::ClaudePermissionMode;

use super::arguments::LaunchOptions;
use super::base_tools::ToolSpecs;
use super::options::LaunchCli;
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::session_start::SessionStart;
use crate::startup_input::{StartupInputOptions, next_startup_sdk_input};
use crate::{
    agent_profiles, background_tasks, model_controls, model_switch_hooks, output_styles,
    peer_messaging, permission_controls, plugins, print_input, print_output, providers, sdk_hooks,
    settings, tui,
};

pub(super) struct SdkInit<'a> {
    pub(super) cwd: &'a Path,
    pub(super) settings: &'a settings::Settings,
    pub(super) mcp_connections: &'a Connections,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) slash_commands: bool,
    pub(super) advisor_enabled: bool,
}

impl SdkInit<'_> {
    pub(super) fn prepare(
        &self,
        output: &mut print_output::Output,
        (backend, model): (Backend, &str),
        tools: Vec<String>,
        fast: model_controls::FastModeStatus,
        api: Option<&providers::Api>,
    ) {
        let SdkInit {
            cwd,
            settings,
            mcp_connections,
            styles,
            context_files,
            plugin_reload,
            slash_commands,
            advisor_enabled,
        } = *self;
        let permission_rules = &settings.permissions;
        let mode = permission_rules
            .active_mode()
            .unwrap_or(ClaudePermissionMode::Manual);
        let model = settings.request_model(backend, model, permission_rules.planning());
        let (servers, errors) = mcp_connections.metadata();
        output.set_mcp_servers(servers, errors);
        output.set_fast_mode_status(fast);
        output.set_connection_info(backend.sdk_connection_info(settings, api));
        output.set_output_style(styles.apply_live_settings());
        output.prepare_init(
            cwd,
            &model,
            mode.name(),
            tools,
            true,
            &permission_rules.additional_directories(),
        );
        let skills = print_output::sdk_skill_commands(context_files);
        let commands = print_output::sdk_commands(
            slash_commands,
            advisor_enabled,
            skills.iter().cloned(),
            mcp_connections,
        )
        .iter()
        .map(|entry| entry["name"].as_str().expect("SDK command name").to_owned())
        .collect::<Vec<_>>();
        let skills = skills
            .iter()
            .map(|entry| entry["name"].as_str().expect("SDK skill name").to_owned())
            .collect::<Vec<_>>();
        let inventory = plugin_reload
            .sdk_inventory
            .lock()
            .expect("SDK plugin inventory");
        output.set_init_inventory(&commands, &skills, &inventory.0);
    }
}

pub(super) fn peer_pending(wake_for_peers: bool, mcp_connections: &Connections) -> bool {
    wake_for_peers
        && mcp_connections
            .peers
            .as_deref()
            .is_some_and(peer_messaging::Session::pending)
}

pub(super) struct StartupInputContext<'a, 'b> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) print_id: &'a Option<String>,
    pub(super) cwd: &'a PathBuf,
    pub(super) settings: &'a settings::Settings,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) start: &'a mut SessionStart<'b>,
    pub(super) name: &'a mut Option<String>,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) model: &'a Option<String>,
    pub(super) command_model: &'a mut Option<String>,
    pub(super) configured_model: &'a mut Option<crate::providers::SelectedModel>,
    pub(super) input_event: &'a mut Option<(Option<String>, serde_json::Value)>,
    pub(super) resume_hook_start: &'a mut Option<tokio::sync::oneshot::Sender<()>>,
    pub(super) sdk_agent_model_pinned: bool,
    pub(super) sdk_agent_default_prompt: Option<String>,
    pub(super) sdk_main_agent: &'a Arc<RwLock<Option<Option<SessionAgent>>>>,
    pub(super) system: &'a str,
    pub(super) agent_catalog: &'a Arc<agent_profiles::Catalog>,
    pub(super) advisor_enabled: bool,
    pub(super) plugin_dirs: &'a [PathBuf],
    pub(super) plugin_archives: &'a [plugins::archives::Archive],
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) mcp_connections: &'a Connections,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) file_rewind: &'a Option<print_input::FileRewind>,
    pub(super) checkpoints: &'a Option<noa_code_tools::checkpoints::FileCheckpoints>,
    pub(super) launch_directories: &'a Vec<(PathBuf, PathBuf)>,
    pub(super) model_controls: &'a model_controls::Controls<'a>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) tool_specs: &'a ToolSpecs<'a>,
    pub(super) launch_source: sdk_hooks::StartSource,
    pub(super) early_start_hook: Option<(sdk_hooks::StartSource, bool)>,
    pub(super) wake_for_peers: bool,
    pub(super) command_start: bool,
    pub(super) automatic_resume: &'a Option<String>,
    pub(super) resume_paused_turn: bool,
    pub(super) startup_schedules: bool,
    pub(super) startup_background: bool,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) stream: &'a mut Option<print_input::Stream>,
}

pub(super) async fn read_startup_input(
    context: StartupInputContext<'_, '_>,
) -> Result<(), ExitCode> {
    let StartupInputContext {
        options,
        cli,
        print_id,
        cwd,
        settings,
        saved_config,
        start,
        name,
        task,
        model,
        command_model,
        configured_model,
        input_event,
        resume_hook_start,
        sdk_agent_model_pinned,
        sdk_agent_default_prompt,
        sdk_main_agent,
        system,
        agent_catalog,
        advisor_enabled,
        plugin_dirs,
        plugin_archives,
        styles,
        mcp_connections,
        context_files,
        permission_controls,
        file_rewind,
        checkpoints,
        launch_directories,
        model_controls,
        plugin_reload,
        tool_specs,
        launch_source,
        early_start_hook,
        wake_for_peers,
        command_start,
        automatic_resume,
        resume_paused_turn,
        startup_schedules,
        startup_background,
        background,
        stream,
    } = context;
    let LaunchOptions {
        slash_commands,
        setup_trigger,
        auto_route,
        provider,
        ..
    } = *options;
    let directories = &settings.directories;
    let permission_rules = &settings.permissions;
    let startup_tool_specs = || tool_specs.specs();
    let startup_peer_pending = || peer_pending(wake_for_peers, mcp_connections);
    if let Some(stream) = stream.as_mut() {
        stream.configure_background_tasks(background.clone());
        stream.configure_background_plugins(plugin_dirs, plugin_archives);
        stream.set_output_styles(styles.catalog());
        stream.configure_mcp(mcp_connections.clone());
        stream.configure_commands(
            print_id.as_deref().expect("stream session ID"),
            context_files,
            slash_commands,
            advisor_enabled,
            print_input::MainAgent {
                catalog: agent_catalog.clone(),
                startup_model: model
                    .clone()
                    .or_else(|| saved_config.map(|config| config.model.clone()))
                    .unwrap_or_else(|| "default".to_owned()),
                model_pinned: sdk_agent_model_pinned,
                default_prompt: sdk_agent_default_prompt,
                current: sdk_main_agent.clone(),
            },
        );
        stream.configure_permission_modes(permission_controls.clone());
        if let (Some(history), Some(store)) = (&file_rewind, &checkpoints) {
            stream.configure_file_rewind(history.clone(), store.clone());
        }
        stream.configure_repository_registration(
            cwd,
            launch_directories.clone(),
            context_files,
            directories,
            permission_rules.clone(),
        );
        let setup_starts_without_input = setup_trigger.is_some()
            && command_start
            && !(auto_route && saved_config.is_none() && model.is_none());
        let startup_input =
            if resume_paused_turn || startup_background || setup_starts_without_input {
                Ok(None)
            } else {
                next_startup_sdk_input(
                    stream,
                    (saved_config, provider, model.as_deref()),
                    (
                        &mut *start,
                        &mut *command_model,
                        &mut *configured_model,
                        &mut *name,
                    ),
                    model_controls,
                    (system, directories, plugin_reload),
                    startup_tool_specs,
                    StartupInputOptions {
                        launch: early_start_hook,
                        background_input: cli.background_input.as_deref(),
                        slash_commands,
                        wake_for_peers,
                        peers: mcp_connections.peers.as_deref(),
                    },
                )
                .await
            };
        match startup_input {
            Ok(Some(input)) => {
                let (next, event) = input.into_task();
                *task = Some(next);
                *input_event = Some(event);
            }
            Ok(None)
                if !stream.ending()
                    && (automatic_resume.is_some()
                        || resume_paused_turn
                        || startup_schedules
                        || startup_background
                        || command_start
                        || startup_peer_pending()
                        || stream.hooks().needs_session_start(launch_source)) => {}
            Ok(None) => {
                drop(resume_hook_start.take());
                directories
                    .take_post_model_switch(model_switch_hooks::POST_WAIT)
                    .await;
                return Err(
                    match std::mem::replace(start, SessionStart::Fresh)
                        .record_configured_model(configured_model.take())
                    {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(error) => fail(&error),
                    },
                );
            }
            Err(error) => return Err(fail(&error.to_string())),
        }
    }
    Ok(())
}
