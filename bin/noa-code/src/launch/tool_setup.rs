use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, RwLock};

use noa_code_tools::{PermissionMode, ProtectedPaths};

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::agent_profiles::Followups;
use crate::agent_profiles::MainAgentTools;
use crate::agent_profiles::SkillRunner;
use crate::background_tasks::Tasks;
use crate::brief::SendUserMessage;
use crate::lsp::Servers;
use crate::mcp::Connections;
use crate::providers::Api;
use crate::providers::Backend;
use crate::run_exit::fail;
use crate::runtime::Terminal;
use crate::settings::DirectorySettings;
use crate::shell_mode::BackgroundKey;
use crate::shell_mode::BackgroundLimits;
use crate::shutdown::Recording;
use crate::tui::permission_notifications::PermissionNotifications;
use crate::{
    agent_profiles, background_sessions, ide, model_controls, peer_messaging, print_input, profile,
    push_notification, settings, shell_mode, task_list, tool_selection, web_tools, workers,
};

pub(super) struct ToolSetup {
    pub(super) review_allowed: bool,
    pub(super) reviewer: Option<Box<dyn noa_code_core::ModelClient>>,
    pub(super) verification: Option<noa_code_tools::Verify>,
    pub(super) tools: Vec<Box<dyn noa_code_core::Tool>>,
    pub(super) subagent_followups: Followups,
    pub(super) save_subagents: bool,
    pub(super) skill_runner: Option<SkillRunner>,
    pub(super) instruct_structured_output: bool,
    pub(super) sdk_agent_tools: MainAgentTools,
}

pub(super) struct ToolSetupContext<'a, W> {
    pub(super) options: &'a LaunchOptions,
    pub(super) agent_catalog: &'a Arc<agent_profiles::Catalog>,
    pub(super) api: &'a Api,
    pub(super) available_shell: &'a Option<noa_code_tools::Bash>,
    pub(super) background: &'a Tasks,
    pub(super) background_bash_limits: Option<BackgroundLimits>,
    pub(super) background_shell: bool,
    pub(super) base_tools: Vec<Box<dyn noa_code_core::Tool>>,
    pub(super) brief_tool: Option<SendUserMessage>,
    pub(super) can_delegate: bool,
    pub(super) verification_plan: Option<noa_code_tools::VerificationPlan>,
    pub(super) cli: &'a LaunchCli,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) explore_model: Option<String>,
    pub(super) file_instructions: &'a Option<Arc<noa_code_agent::FileInstructionLookup>>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) instruction_range: &'a std::ops::Range<usize>,
    pub(super) language_servers: &'a Servers,
    pub(super) legacy_tasks: bool,
    pub(super) load_skills: bool,
    pub(super) max_turns: usize,
    pub(super) mcp_connections: &'a Connections,
    pub(super) mcp_skill_source: Option<Arc<dyn noa_code_tools::mcp::SkillSource>>,
    pub(super) model: &'a String,
    pub(super) model_controls: &'a model_controls::Controls<'a>,
    pub(super) parent_has_plan_file: bool,
    pub(super) permission_notifications: &'a Option<Arc<PermissionNotifications>>,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) permissions: PermissionMode,
    pub(super) profile: &'a Option<profile::Profile>,
    pub(super) protected: &'a ProtectedPaths,
    pub(super) provider: Backend,
    pub(super) recording: &'a Recording,
    pub(super) review_model: &'a Option<String>,
    pub(super) session_agent: &'a mut Option<noa_code_agent::SessionAgent>,
    pub(super) session_model_selection: Arc<RwLock<(String, String)>>,
    pub(super) setting_sources: Option<&'a str>,
    pub(super) settings: &'a settings::Settings,
    pub(super) stream: &'a mut Option<print_input::Stream>,
    pub(super) structured_tool: Option<noa_code_tools::StructuredOutput>,
    pub(super) subagent_appendix: String,
    pub(super) system: &'a String,
    pub(super) terminal: &'a mut Terminal,
    pub(super) tool_background_key: &'a Option<BackgroundKey>,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) web_kinds: W,
}

pub(super) fn assemble_tools<W, I>(context: ToolSetupContext<'_, W>) -> Result<ToolSetup, ExitCode>
where
    W: Fn() -> I,
    I: Iterator<Item = noa_code_tools::WebTool>,
{
    let ToolSetupContext {
        options,
        agent_catalog,
        api,
        available_shell,
        background,
        background_bash_limits,
        background_shell,
        mut base_tools,
        brief_tool,
        can_delegate,
        verification_plan,
        cli,
        context_files,
        cwd,
        directories,
        explore_model,
        file_instructions,
        ide_session,
        instruction_range,
        language_servers,
        legacy_tasks,
        load_skills,
        max_turns,
        mcp_connections,
        mcp_skill_source,
        model,
        model_controls,
        parent_has_plan_file,
        permission_notifications,
        permission_rules,
        permissions,
        profile,
        protected,
        provider,
        recording,
        review_model,
        session_agent,
        session_model_selection,
        setting_sources,
        settings,
        stream,
        structured_tool,
        subagent_appendix,
        system,
        terminal,
        tool_background_key,
        tool_selection,
        web_kinds,
    } = context;
    let LaunchOptions {
        ref allowed_tools,
        approve,
        bare,
        explore_provider,
        explorer,
        instruction_sources,
        interactive,
        interactive_terminal,
        print,
        review,
        review_provider,
        slash_commands,
        streamed_input,
        ..
    } = *options;
    let review_allowed = !bare && !permission_rules.has_read_restrictions();
    if options.review_fix && !review_allowed {
        return Err(fail("--review-fix requires access to the workspace diff"));
    }
    terminal.review_fix = options.review_fix;
    if review && !review_allowed {
        eprintln!("Review unavailable with the active Claude Code file permissions.");
    }
    let reviewer = if review && review_allowed {
        let session = if review_provider == provider {
            model
        } else {
            ""
        };
        match review_provider.reviewer(review_model.as_deref(), settings, session) {
            Ok(client) => Some(client),
            Err(e) => return Err(fail(&format!("reviewer: {e}"))),
        }
    } else {
        None
    };
    let verification = verification_plan.map(|plan| {
        noa_code_tools::Verify::new(plan, permissions, approve, protected.clone())
            .with_permission_rules(permission_rules.clone())
    });
    if !explorer && tool_selection.permits("explore") {
        let worker_backend = explore_provider.unwrap_or(provider);
        let worker_model = if worker_backend == provider && explore_model.is_none() {
            worker_backend.automatic_model(Some(model.clone()), None)
        } else {
            worker_backend.model(explore_model)
        };
        let worker_model = match worker_model {
            Ok(model) => model,
            Err(e) => return Err(fail(&format!("explorer: {e}"))),
        };
        let worker_api = if worker_backend == provider {
            api.clone()
        } else {
            match worker_backend.api_for(Some(settings)) {
                Ok(mut api) => {
                    worker_backend.configure_request(&mut api, settings);
                    api
                }
                Err(e) => return Err(fail(&format!("explorer: {e}"))),
            }
        };
        let explore = workers::explorer(
            worker_backend,
            worker_model,
            worker_api,
            cwd.clone(),
            permissions != PermissionMode::ReadOnly,
            workers::ExplorerOptions {
                tools: tool_selection.clone(),
                slash_commands,
                setting_sources: setting_sources.map(str::to_owned),
                permissions: permission_rules.clone(),
            },
        );
        base_tools.push(tool_selection::with_live_permissions(
            explore,
            permission_rules,
        ));
    }
    let mut tools = base_tools;
    if !explorer && provider == Backend::Anthropic {
        let client = web_tools::client(api.clone(), settings, session_model_selection.clone());
        let search_limit =
            settings.web_search_limit(interactive_terminal && !print && !streamed_input);
        terminal.web_search_limit = Some(search_limit.clone());
        tools.extend(web_kinds().map(|kind| {
            Box::new(web_tools::Web {
                kind,
                client: web_tools::WebClient::Session(client.clone()),
                rules: permission_rules.clone(),
                approve,
                search_limit: search_limit.clone(),
                background: background.clone(),
            }) as Box<dyn noa_code_core::Tool>
        }));
    }
    if (instruction_sources.project
        && (profile.is_some() || (interactive || streamed_input) && load_skills))
        || !context_files.is_empty()
    {
        tools.push(Box::new(context_files.clone()));
    }
    let offer_verification_tool = verification.is_some() && tool_selection.permits("verify");
    if let Some(verification) = &verification
        && offer_verification_tool
    {
        tools.push(Box::new(verification.clone()));
    }
    let monitor = available_shell.as_ref().filter(|_| {
        tool_background_key.is_some()
            && tool_selection.permits("Monitor")
            && !tool_selection.denies("bash")
    });
    tool_selection.filter(&mut tools);
    if !explorer
        && (task_list::supported_model(model)
            || settings
                .model_environment("CLAUDE_CODE_ENABLE_TODO_TOOLS")
                .as_deref()
                == Some("1")
            || task_list::NAMES.iter().any(|name| {
                tool_selection.requests(name)
                    || !permission_rules.only_managed_permission_rules()
                        && allowed_tools
                            .iter()
                            .flat_map(|rule| rule.split(|c: char| c == ',' || c.is_whitespace()))
                            .any(|rule| rule.eq_ignore_ascii_case(name))
            }))
    {
        let task_tools = |legacy| {
            background
                .checklist()
                .tools(
                    legacy,
                    permission_rules.clone(),
                    approve,
                    directories.clone(),
                    session_agent.as_ref().map(|agent| agent.name.clone()),
                )
                .filter(|tool| tool_selection.permits(&tool.spec().name))
        };
        tools.extend(task_tools(legacy_tasks));
        if !legacy_tasks && tool_selection.requests("TodoWrite") {
            tools.extend(task_tools(true));
        }
    }
    let subagent_followups = agent_profiles::Followups::default();
    let save_subagents = can_delegate && tool_selection.permits("SendMessage");
    let monitor_timeout_ms = monitor.map(|_| {
        if print && !streamed_input {
            600_000
        } else {
            1_800_000
        }
    });
    if let Some((bash, max_ms)) = monitor.zip(monitor_timeout_ms) {
        tools.push(Box::new(shell_mode::Monitor {
            bash: bash.clone(),
            tasks: background.clone(),
            max_ms,
            proxy: shell_mode::ProxySettings::from_environment(|key| {
                settings.monitor_network_environment(key)
            }),
            policy: settings.managed_plugins.clone(),
        }));
    }
    if (monitor.is_some()
        || can_delegate && background_shell
        || tool_selection.requests("TaskStop"))
        && tool_selection.permits("TaskStop")
    {
        tools.push(background.stop_tool(permission_rules.clone(), approve));
    }
    let skill_runner = if can_delegate {
        let without_plan = if parent_has_plan_file {
            noa_code_tools::session_tools_with_file_feedback(
                permissions,
                approve,
                protected.clone(),
                permission_rules.clone(),
                None,
                None,
            )
            .0
            .into_iter()
            .filter(|tool| matches!(tool.spec().name.as_str(), "read" | "edit" | "write"))
            .collect()
        } else {
            Vec::new()
        };
        let delegator = agent_profiles::Delegator {
            mcp: terminal.mcp.clone(),
            catalog: agent_catalog.clone(),
            backend: provider,
            api: api.clone(),
            model: session_model_selection,
            settings: settings.clone(),
            compaction: model_controls.compaction.clone(),
            thinking: model_controls.launch_thinking(),
            approve,
            system_update: directories.system_update.clone(),
            primary_instructions: system[instruction_range.clone()].to_owned(),
            file_instructions: file_instructions.clone(),
            max_turns,
            permissions,
            protected: protected.clone(),
            verification: profile
                .as_ref()
                .filter(|_| offer_verification_tool)
                .map(|profile| profile.verify.clone()),
            context_files: context_files.clone(),
            language_servers: language_servers.clone(),
            appendix: subagent_appendix,
            interactive: interactive && !print,
            live_background: terminal.live_background,
            background_worker: cli.background_input.is_some(),
            selection: tool_selection.clone(),
            cwd: cwd.clone(),
            background: background.clone(),
            shutdown: print.then(|| recording.clone()),
            shell_background: tool_background_key
                .clone()
                .map(|key| (key, background_bash_limits)),
            monitor_timeout_ms,
        };
        Some(delegator.attach_with_mcp_skills(
            &mut tools,
            without_plan,
            save_subagents.then(|| subagent_followups.clone()),
            mcp_skill_source,
        ))
    } else {
        None
    };
    if let Some(session) = &mcp_connections.peers {
        if tool_selection.permits("ListAgents") {
            tools.push(tool_selection::with_live_permissions(
                Box::new(peer_messaging::List {
                    session: session.clone(),
                    approve,
                }),
                permission_rules,
            ));
        }
        if tool_selection.permits("SendMessage") {
            let existing = tools
                .iter()
                .position(|tool| tool.spec().name == "SendMessage")
                .map(|index| tools.remove(index));
            tools.push(tool_selection::with_live_permissions(
                Box::new(peer_messaging::Send {
                    session: session.clone(),
                    existing,
                    approve,
                }),
                permission_rules,
            ));
        }
    }
    if let Some(tool) = brief_tool {
        tools.push(Box::new(tool));
    }
    if !explorer
        && tool_selection.permits(push_notification::NAME)
        && let Some(notifications) = &permission_notifications
    {
        tools.push(Box::new(push_notification::PushNotification {
            notifications: notifications.clone(),
            presence_check: settings
                .model_environment(push_notification::DISABLE_PRESENCE_CHECK)
                .as_deref()
                != Some("1"),
        }));
    }
    tools.extend(
        ide_session
            .iter()
            .flat_map(ide::Session::tools)
            .filter(|tool| tool_selection.permits(&tool.spec().name)),
    );
    if !explorer && tool_selection.permits("bash") && !permission_rules.can_use_bash() {
        eprintln!("Bash unavailable with the active Claude Code permission or sandbox rules.");
    }
    tools.extend(
        background
            .schedules()
            .tools()
            .filter(|tool| tool_selection.permits(&tool.spec().name))
            .map(|tool| tool_selection::with_live_permissions(tool, permission_rules)),
    );
    let instruct_structured_output = structured_tool.is_some();
    if let Some(tool) = structured_tool {
        tools.push(Box::new(tool));
    }
    let mut tools = tools
        .into_iter()
        .map(tool_selection::with_skill_availability)
        .collect();
    if let Some(agent) = stream.as_ref().and_then(|stream| stream.main_agent())
        && agent != *session_agent
    {
        if let Err(error) = background_sessions::record_main_agent(
            cli.background_input.as_deref(),
            agent.as_ref().map(|agent| agent.name.as_str()),
        ) {
            return Err(fail(&format!(
                "cannot record the background agent: {error}"
            )));
        }
        *session_agent = agent;
    }
    let mut sdk_agent_tools = agent_profiles::MainAgentTools::default();
    if streamed_input {
        terminal.agent_tools = match sdk_agent_tools.apply(&mut tools, session_agent.as_ref()) {
            Ok(selection) => selection,
            Err(error) => return Err(fail(&error)),
        };
    }
    Ok(ToolSetup {
        review_allowed,
        reviewer,
        verification,
        tools,
        subagent_followups,
        save_subagents,
        skill_runner,
        instruct_structured_output,
        sdk_agent_tools,
    })
}
