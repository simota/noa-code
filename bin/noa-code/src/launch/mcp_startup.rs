use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_tools::{Approval, PermissionMode};

use super::agent_selection::{AgentCatalog, AgentSelection};
use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::mcp::Connections;
use crate::mcp::ExplicitServers;
use crate::model_diagnostics::{LogLevel, ModelDiagnostics};
use crate::providers::Backend;
use crate::run_exit::{fail, fail_startup};
use crate::session_start::SessionStart;
use crate::settings::{DirectorySettings, managed::Customization};
use crate::tui::{
    notification_channel::NotificationChannel, permission_notifications::PermissionNotifications,
};
use crate::{
    background_tasks, ide, mcp, peer_messaging, print_input, print_output, providers, settings,
    tool_selection, tui,
};

pub(super) struct McpSetup {
    pub(super) ide_session: Option<ide::Session>,
    pub(super) mcp_connections: Connections,
    pub(super) notification_channel: NotificationChannel,
    pub(super) permission_notifications: Option<Arc<PermissionNotifications>>,
    pub(super) mcp_dialog: Option<bool>,
    pub(super) _mcp_hook_directories: Arc<DirectorySettings>,
}

pub(super) struct McpContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a LaunchCli,
    pub(super) cwd: &'a PathBuf,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) settings: &'a settings::Settings,
    pub(super) plugins: &'a Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) catalog: &'a AgentCatalog,
    pub(super) agents: &'a AgentSelection,
    pub(super) checked_mcp: Option<ExplicitServers>,
    pub(super) peers: Option<Arc<peer_messaging::Session>>,
    pub(super) emit_startup_failures: bool,
    pub(super) permissions: PermissionMode,
    pub(super) print_id: &'a Option<String>,
    pub(super) startup_backend: Backend,
    pub(super) model_diagnostics: &'a Option<ModelDiagnostics>,
    pub(super) structured_output: &'a mut Option<print_output::Output>,
    pub(super) mcp_permission_prompt: &'a Option<String>,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) stream: &'a mut Option<print_input::Stream>,
}

pub(super) async fn start_mcp(
    context: McpContext<'_>,
) -> Result<(McpSetup, tokio::task::JoinSet<()>), ExitCode> {
    let McpContext {
        options,
        cli,
        cwd,
        start,
        settings,
        plugins,
        catalog,
        agents,
        checked_mcp,
        peers,
        emit_startup_failures,
        permissions,
        print_id,
        startup_backend,
        model_diagnostics,
        structured_output,
        mcp_permission_prompt,
        tool_selection,
        background,
        stream,
    } = context;
    let LaunchOptions {
        approve,
        interactive_terminal,
        print,
        rich,
        explorer,
        strict_mcp_config,
        safe_mode,
        restricted,
        bare,
        ref claude_config,
        streamed_input,
        ref mcp_config,
        slash_commands,
        ..
    } = *options;
    let directories = &settings.directories;
    let permission_rules = &settings.permissions;
    let approve_mcp_project: Approval = if interactive_terminal {
        approve
    } else {
        |_| false
    };
    let mcp_hook_directories = Arc::new(directories.clone());
    let mcp_dialog = (interactive_terminal && !print && io::stderr().is_terminal()).then_some(rich);
    let permission_notifications = if mcp_dialog.is_some() {
        let preferred = settings.notification_preference().0;
        let channel = NotificationChannel::from_preference(&preferred).await;
        Some(Arc::new(PermissionNotifications::new(
            directories.clone(),
            cwd.clone(),
            channel,
        )))
    } else {
        None
    };
    if let Some(notifications) = &permission_notifications {
        background.configure_permission_notifications(notifications);
    }
    let notification_channel = permission_notifications
        .as_deref()
        .map_or(NotificationChannel::None, PermissionNotifications::channel);
    let (mut mcp_connections, mcp_startup) = connect_mcp(McpStartupContext {
        options,
        cli,
        cwd,
        settings,
        plugins,
        catalog,
        agents,
        approve_mcp_project,
        checked_mcp,
        emit_startup_failures,
        mcp_dialog,
        mcp_hook_directories: &mcp_hook_directories,
        permissions,
        print_id,
        startup_backend,
        stream,
        tool_selection,
    })?;
    mcp_connections.peers = peers;
    if let Some(saved) = start.continuing_snapshot()
        && let Err(error) = mcp_connections
            .held_skills
            .restore(&saved.context.mcp_skill_manifests)
    {
        return Err(fail(&error.to_string()));
    }
    let ide_session = (!explorer
        && !strict_mcp_config
        && !safe_mode
        && !restricted
        && !settings.managed_plugins.locks(Customization::Mcp)
        && !mcp_connections.has_server("ide"))
    .then(|| {
        ide::Session::new(
            claude_config.as_deref(),
            &settings.mcp,
            permission_rules.clone(),
            permissions,
            approve,
        )
        .with_options(
            settings.ide_host_override(),
            settings.ide_skip_valid_check(),
            settings.auto_connect_ide(),
            settings.auto_install_ide_extension(),
        )
    });
    if (cli.ide || !bare)
        && let Some(session) = &ide_session
    {
        session
            .auto_connect(cwd, cli.ide, interactive_terminal && !print)
            .await;
    }
    if let Some(stream) = stream.as_mut() {
        stream.configure_ide(ide_session.clone());
    }
    if !explorer && !safe_mode {
        let hook_connect_timeout = settings
            .model_environment("MCP_TIMEOUT")
            .and_then(|value| value.parse().ok())
            .unwrap_or(30_000);
        directories.configure_mcp_hooks(
            mcp_connections.clone(),
            std::time::Duration::from_millis(hook_connect_timeout),
        );
    }
    tokio::join!(
        Box::pin(mcp_connections.wait_for_startup(
            settings,
            print,
            streamed_input,
            !mcp_config.is_empty() || !cli.eval_mcp_plugins.is_empty(),
        )),
        async {
            if let Some(tool) = &mcp_permission_prompt {
                mcp_connections
                    .wait_for_permission_prompt_tool(settings, tool)
                    .await;
            }
        },
    );
    let mcp_diagnostics = model_diagnostics
        .as_ref()
        .filter(|diagnostics| diagnostics.logs(LogLevel::Error, "mcp"));
    if structured_output.is_some() || mcp_diagnostics.is_some() {
        let (servers, errors) = mcp_connections.metadata();
        if let Some(diagnostics) = mcp_diagnostics {
            diagnostics.log(LogLevel::Debug, "mcp", || {
                let connected = servers
                    .iter()
                    .filter(|server| server["status"] == "connected")
                    .count();
                format!(
                    "Startup connections: {connected} connected out of {} configured",
                    servers.len()
                )
            });
            if !errors.is_empty() {
                diagnostics.log(LogLevel::Error, "mcp", || {
                    format!("{} server connection failures", errors.len())
                });
            }
        }
        if let Some(output) = structured_output.as_mut() {
            output.set_mcp_servers(servers, errors);
            if slash_commands {
                output.set_mcp_commands(mcp_connections.prompt_commands());
            }
        }
    }
    if let Some(stream) = stream.as_mut() {
        let permission_notifications_disabled = settings
            .model_environment(settings::DISABLE_PERMISSION_PROMPT_NOTIFY_HOOKS)
            .as_deref()
            .is_some_and(settings::enabled_switch);
        stream.configure_observer_hooks(&settings.directories, !permission_notifications_disabled);
    }
    Ok((
        McpSetup {
            ide_session,
            mcp_connections,
            notification_channel,
            permission_notifications,
            mcp_dialog,
            _mcp_hook_directories: mcp_hook_directories,
        },
        mcp_startup,
    ))
}

struct McpStartupContext<'a> {
    options: &'a LaunchOptions,
    cli: &'a LaunchCli,
    cwd: &'a PathBuf,
    settings: &'a settings::Settings,
    plugins: &'a Arc<[noa_code_tools::LocalPlugin]>,
    catalog: &'a AgentCatalog,
    agents: &'a AgentSelection,
    approve_mcp_project: Approval,
    checked_mcp: Option<ExplicitServers>,
    emit_startup_failures: bool,
    mcp_dialog: Option<bool>,
    mcp_hook_directories: &'a Arc<DirectorySettings>,
    permissions: PermissionMode,
    print_id: &'a Option<String>,
    startup_backend: Backend,
    stream: &'a mut Option<print_input::Stream>,
    tool_selection: &'a tool_selection::Selection,
}

fn connect_mcp(
    context: McpStartupContext<'_>,
) -> Result<(Connections, tokio::task::JoinSet<()>), ExitCode> {
    let McpStartupContext {
        options,
        cli,
        cwd,
        settings,
        plugins,
        catalog: agent_definitions,
        agents,
        approve_mcp_project,
        checked_mcp,
        emit_startup_failures,
        mcp_dialog,
        mcp_hook_directories,
        permissions,
        print_id,
        startup_backend,
        stream,
        tool_selection,
    } = context;
    let LaunchOptions {
        approve,
        bare,
        ref claude_config,
        deny_unanswered_permissions,
        explorer,
        instruction_sources,
        interactive_terminal,
        ref mcp_config,
        permission_host,
        print,
        restricted,
        safe_mode,
        slash_commands,
        streamed_input,
        strict_mcp_config,
        ..
    } = *options;
    let AgentCatalog {
        ref active_agent,
        ref agent_catalog,
        ref definitions,
    } = *agent_definitions;
    let session_agent = &agents.session_agent;
    let directories = &settings.directories;
    let permission_rules = &settings.permissions;
    let (mcp_connections, _mcp_startup) = if explorer || safe_mode {
        (mcp::Connections::default(), tokio::task::JoinSet::new())
    } else {
        let explicit =
            match checked_mcp.map_or_else(|| mcp::ExplicitServers::read(mcp_config, false), Ok) {
                Ok(explicit) => explicit,
                Err(error) => return Err(fail(&error)),
            };
        let mut catalog = if bare || restricted {
            mcp::Catalog::from_explicit(explicit)
        } else {
            match mcp::Catalog::load(
                cwd,
                claude_config.as_deref(),
                settings.managed_plugins.mcp_sources(instruction_sources),
                permission_rules,
                explicit,
                strict_mcp_config,
            ) {
                Ok(catalog) => catalog,
                Err(error) => return Err(fail(&error)),
            }
        };
        if !bare && !restricted {
            catalog.add_managed(settings.managed_plugins.managed_mcp_servers());
        }
        if !strict_mcp_config {
            catalog.add_plugins(plugins, cwd);
        }
        if !cli.eval_mcp_plugins.is_empty() && settings.managed_plugins.sideload_flags_disabled() {
            return Err(fail_startup(
                emit_startup_failures,
                "sideload_flags_disabled",
                "Eval MCP plugin blocked by managed disableSideloadFlags",
                print_id.as_deref(),
            ));
        }
        for root in &cli.eval_mcp_plugins {
            let name = root
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("eval-skill");
            let plugin =
                match noa_code_tools::LocalPlugin::load_installed(root, name, permission_rules) {
                    Ok(plugin) => plugin,
                    Err(error) => {
                        return Err(fail(&format!("Cannot load eval MCP servers: {error}")));
                    }
                };
            catalog.add_eval_plugin(plugin, cwd);
        }
        let mut channels = std::collections::BTreeMap::new();
        if let Some(dialog) = mcp_dialog
            && !streamed_input
            && startup_backend == Backend::Anthropic
            && providers::supports_mcp_channels(settings)
            && (!cli.channels.is_empty() || !cli.dangerously_load_development_channels.is_empty())
        {
            let policy = settings.mcp_channel_policy();
            if policy.enabled {
                for entry in &cli.channels {
                    if let Some(approval) = policy.approval(entry) {
                        channels.insert(entry.clone(), approval);
                    } else {
                        eprintln!("MCP channel {entry} is outside the approved plugin list");
                    }
                }
                let development = &cli.dangerously_load_development_channels;
                if !development.is_empty() {
                    match tui::confirm_development_channels(development, dialog) {
                        Ok(true) => channels.extend(
                            development
                                .iter()
                                .cloned()
                                .map(|entry| (entry, mcp::channels::Approval::Explicit)),
                        ),
                        Ok(false) => return Err(ExitCode::SUCCESS),
                        Err(error) => return Err(fail(&error.to_string())),
                    }
                }
                if !channels.is_empty() {
                    eprintln!(
                        "MCP channels · {}",
                        channels
                            .keys()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
            } else {
                eprintln!("MCP channels are disabled by managed settings");
            }
        }
        let mcp_agent = active_agent.as_ref().or_else(|| {
            session_agent
                .as_ref()
                .and_then(|agent| definitions.get(&agent.name))
        });
        catalog
            .with_channels(channels)
            .with_project_approval_dialog(mcp_dialog)
            .with_interactive_list_updates(interactive_terminal && !print && !streamed_input)
            .with_mcp_skills(
                (slash_commands && interactive_terminal && !print && !streamed_input)
                    .then(|| settings.permission_files.clone()),
            )
            .with_elicitation(
                mcp_hook_directories,
                mcp_dialog.is_some(),
                deny_unanswered_permissions,
            )
            .with_discovery_cache(settings, claude_config.as_deref())
            .with_environment(settings)
            .with_profile_access(if restricted {
                mcp::ProfileAccess::Disabled
            } else if strict_mcp_config || settings.managed_plugins.locks(Customization::Mcp) {
                mcp::ProfileAccess::ExplicitOnly
            } else {
                mcp::ProfileAccess::FilesAndExplicit
            })
            .with_profile_servers(
                mcp_agent
                    .filter(|agent| !agent.mcp_servers.is_empty())
                    .map(|agent| agent_catalog.mcp_servers(agent)),
                &settings.mcp,
            )
            .with_sdk_host(
                stream
                    .as_ref()
                    .map(|stream| stream.mcp_host().with_approval(permission_host)),
            )
            .with_session_id(directories.shell_session_id())
            .start(
                cwd,
                permission_rules,
                permissions,
                tool_selection,
                &settings.mcp,
                (approve_mcp_project, approve),
            )
    };
    Ok((mcp_connections, _mcp_startup))
}
