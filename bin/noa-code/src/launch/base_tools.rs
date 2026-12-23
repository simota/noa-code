use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use noa_code_agent::{AskUser, SessionAgent, SessionConfig};
use noa_code_tools::{Approval, PermissionMode, ProtectedPaths};

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::approval_dialog::{ask_user, ask_user_tui};
use crate::providers::Backend;
use crate::session_start::SessionStart;
use crate::tui::notification_channel::NotificationChannel;
use crate::{
    background_tasks, brief, context_view, ide, lsp, managed_sessions, mcp, permission_controls,
    providers, sdk_hooks, settings, shell_mode, tool_selection, web_tools,
};

pub(super) struct BaseTools {
    pub(super) sdk_main_agent: Arc<RwLock<Option<Option<SessionAgent>>>>,
    pub(super) brief_tool: Option<brief::SendUserMessage>,
    pub(super) anthropic_start: bool,
    pub(super) shell_tool: Option<noa_code_tools::Bash>,
    pub(super) mcp_skill_source: Option<Arc<dyn noa_code_tools::mcp::SkillSource>>,
    pub(super) can_delegate: bool,
    pub(super) available_shell: Option<noa_code_tools::Bash>,
    pub(super) base_tools: Vec<Box<dyn noa_code_core::Tool>>,
    pub(super) background_bash_limits: Option<shell_mode::BackgroundLimits>,
    pub(super) tool_background_key: Option<shell_mode::BackgroundKey>,
    pub(super) local_questions: bool,
    pub(super) mcp_background: Option<(Option<Duration>, noa_code_tools::mcp::TaskMode)>,
    pub(super) mcp_tasks: noa_code_tools::mcp::TaskMode,
    pub(super) carried_mcp_tasks: Vec<mcp::tasks::Carried>,
    pub(super) startup_mcp_tasks: Vec<mcp::tasks::SavedTask>,
    pub(super) mcp_restore: Option<(Option<bool>, NotificationChannel)>,
    pub(super) background_shell: bool,
    pub(super) parent_has_plan_file: bool,
}

pub(super) struct BaseToolContext<'a> {
    pub(super) options: &'a LaunchOptions,
    pub(super) cli: &'a mut LaunchCli,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) launch_source: sdk_hooks::StartSource,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) settings: &'a settings::Settings,
    pub(super) permissions: PermissionMode,
    pub(super) protected: &'a ProtectedPaths,
    pub(super) launch_directories: &'a Vec<(PathBuf, PathBuf)>,
    pub(super) mcp_dialog: Option<bool>,
    pub(super) notification_channel: NotificationChannel,
    pub(super) mcp_connections: &'a mcp::Connections,
    pub(super) language_servers: &'a lsp::Servers,
    pub(super) load_skills: bool,
    pub(super) plan_file: Option<Arc<noa_code_tools::PlanFile>>,
    pub(super) plan_tool_context: bool,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) bypass_available: bool,
    pub(super) mcp_permission_prompt: &'a Option<String>,
    pub(super) monitors: &'a Option<Arc<shell_mode::PluginMonitors>>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) background: &'a background_tasks::Tasks,
}

pub(super) async fn prepare_base_tools(context: BaseToolContext<'_>) -> BaseTools {
    let BaseToolContext {
        options,
        cli,
        start,
        launch_source,
        saved_config,
        settings,
        permissions,
        protected,
        launch_directories,
        mcp_dialog,
        notification_channel,
        mcp_connections,
        language_servers,
        load_skills,
        plan_file,
        plan_tool_context,
        permission_controls,
        bypass_available,
        mcp_permission_prompt,
        monitors,
        context_files,
        tool_selection,
        background,
    } = context;
    let LaunchOptions {
        interactive_terminal,
        print,
        explorer,
        safe_mode,
        streamed_input,
        bare,
        rich,
        hosted_plan_review,
        permission_host,
        provider,
        approve,
        ..
    } = *options;
    let permission_rules = &settings.permissions;
    let parent_has_plan_file = plan_file.is_some();
    let background_shell = settings.background_tasks_enabled();
    let interactive_mcp = interactive_terminal && !print;
    let mcp_restore = (!cli.no_session_persistence
        && !explorer
        && !safe_mode
        && (interactive_mcp || streamed_input))
        .then_some((mcp_dialog, notification_channel));
    let startup_mcp_tasks = if mcp_restore.is_some()
        && launch_source == sdk_hooks::StartSource::Resume
        && let SessionStart::InPlace(session) = &start
    {
        session
            .storage_identity()
            .and_then(|identity| {
                mcp::tasks::Store::for_transcript(session.path(), identity)
                    .load(&session.snapshot().messages)
            })
            .unwrap_or_else(|error| {
                eprintln!("Cannot load MCP tasks for resume: {error}");
                Vec::new()
            })
    } else {
        Vec::new()
    };
    let mut carried_mcp_tasks = std::mem::take(&mut cli.carried_mcp_tasks);
    if mcp_restore.is_none()
        || !interactive_mcp
        || launch_source != sdk_hooks::StartSource::Resume
        || !matches!(&start, SessionStart::InPlace(_))
    {
        carried_mcp_tasks.clear();
    }
    let auto_background = settings
        .model_environment("CLAUDE_AUTO_BACKGROUND_TASKS")
        .as_deref()
        == Some("1");
    let mcp_delay = settings
        .model_environment("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(120_000);
    let mcp_task_background = mcp_delay != 0
        && settings
            .model_environment("CLAUDE_CODE_DISABLE_MCP_TASK_BACKGROUND")
            .as_deref()
            != Some("1");
    let mcp_tasks = if mcp_task_background && (interactive_mcp || streamed_input && auto_background)
    {
        noa_code_tools::mcp::TaskMode::Background
    } else if interactive_mcp {
        noa_code_tools::mcp::TaskMode::Foreground
    } else {
        noa_code_tools::mcp::TaskMode::Disabled
    };
    let mcp_delay = (mcp_delay != 0 && background_shell && (interactive_mcp || auto_background))
        .then(|| std::time::Duration::from_millis(mcp_delay));
    let mcp_background = (mcp_delay.is_some()
        || mcp_tasks != noa_code_tools::mcp::TaskMode::Disabled)
        .then_some((mcp_delay, mcp_tasks));
    let local_questions = interactive_terminal
        && !print
        && !explorer
        && !permission_rules.prompts_disabled()
        && io::stderr().is_terminal();
    let tool_background_key = ((interactive_terminal || print) && background_shell)
        .then(shell_mode::BackgroundKey::default);
    background.set_pressure_reap_disabled(settings.bg_shell_pressure_reap_disabled());
    let background_bash_limits = print.then(|| settings.background_bash_limits(streamed_input));
    let language_tool = lsp::LanguageTool::new(
        language_servers.clone(),
        permission_rules.clone(),
        launch_directories.clone().into(),
    );
    let (mut base_tools, available_shell) = if explorer {
        (
            noa_code_tools::session_read_tools(permission_rules.clone(), approve),
            None,
        )
    } else {
        let (mut tools, shell) = noa_code_tools::session_tools_with_file_feedback(
            permissions,
            approve,
            protected.clone(),
            permission_rules.clone(),
            plan_file,
            (!bare && !tool_selection.denies(lsp::NAME)).then(|| {
                Arc::new(language_tool.clone()) as Arc<dyn noa_code_tools::FileChangeFeedback>
            }),
        );
        let shell = attach_powershell_tool(
            shell
                .with_git_instructions(settings.git_instructions_enabled())
                .with_git_attribution(settings.git_attribution_instructions()),
            settings,
            approve,
            permission_rules,
            &mut tools,
        );
        let shell = if cli.no_session_persistence
            || std::env::var_os(managed_sessions::CHILD_PERSISTENCE_DISABLED).is_some()
        {
            shell.with_environment(vec![(
                managed_sessions::CHILD_PERSISTENCE_DISABLED.into(),
                if cli.no_session_persistence { "1" } else { "0" }.into(),
            )])
        } else {
            shell
        };
        if let Some(tool) = tools.iter_mut().find(|tool| tool.spec().name == "bash") {
            *tool = if let Some(key) = &tool_background_key {
                Box::new(shell_mode::AgentBash {
                    bash: shell.clone(),
                    tasks: background.clone(),
                    key: key.clone(),
                    limits: background_bash_limits,
                    isolated_process: true,
                })
            } else {
                Box::new(shell.clone())
            };
        }
        if plan_tool_context {
            tools.extend(permission_controls.plan_tools(rich, hosted_plan_review));
        }
        if (print && (permission_host || mcp_permission_prompt.is_some())) || local_questions {
            tools.push(Box::new(noa_code_tools::AskUserQuestion(
                permission_rules.clone(),
            )));
        }
        if local_questions {
            let tool = Box::new(AskUser(if rich { ask_user_tui } else { ask_user }));
            tools.push(tool_selection::with_live_permissions(
                tool,
                permission_rules,
            ));
        }
        (tools, Some(shell))
    };
    if let (Some(monitors), Some(shell)) = (monitors, &available_shell) {
        Box::pin(monitors.enable(shell.clone())).await;
    }
    let can_delegate = !explorer && tool_selection.permits("Agent");
    let mcp_skill_source: Option<Arc<dyn noa_code_tools::mcp::SkillSource>> =
        (load_skills && !explorer && interactive_terminal && !print && !streamed_input).then(
            || {
                Arc::new(mcp::ModelSkills::new(
                    mcp_connections.clone(),
                    bypass_available,
                )) as _
            },
        );
    if load_skills && !explorer {
        let skill_tool = match (&mcp_skill_source, can_delegate) {
            (Some(source), false) => context_files.skill_tool_with_mcp(source.clone()),
            _ => context_files.skill_tool(),
        };
        base_tools.push(skill_tool);
    }
    if !explorer && tool_selection.permits(lsp::NAME) {
        base_tools.push(Box::new(language_tool));
    }
    let shell_tool = available_shell
        .as_ref()
        .filter(|_| tool_selection.permits("bash"))
        .cloned();
    let anthropic_start = saved_config.map_or(
        provider.unwrap_or(Backend::Anthropic) == Backend::Anthropic,
        |config| config.provider == "anthropic",
    );
    let brief_tool = (!explorer
        && tool_selection.permits(brief::NAME)
        && (cli.brief
            || settings
                .model_environment("CLAUDE_CODE_BRIEF")
                .as_deref()
                .is_some_and(brief::enabled)))
    .then(|| brief::SendUserMessage {
        rules: permission_rules.clone(),
        approve,
    });
    let sdk_main_agent = Arc::new(RwLock::new(None));
    BaseTools {
        sdk_main_agent,
        brief_tool,
        anthropic_start,
        shell_tool,
        mcp_skill_source,
        can_delegate,
        available_shell,
        base_tools,
        background_bash_limits,
        tool_background_key,
        local_questions,
        mcp_background,
        mcp_tasks,
        carried_mcp_tasks,
        startup_mcp_tasks,
        mcp_restore,
        background_shell,
        parent_has_plan_file,
    }
}

pub(super) fn web_kinds(
    settings: &settings::Settings,
) -> impl Iterator<Item = noa_code_tools::WebTool> + '_ {
    web_tools::TOOLS
        .into_iter()
        .filter(|kind| *kind != noa_code_tools::WebTool::Fetch || settings.web_fetch_enabled())
}

pub(super) struct ToolSpecs<'a> {
    pub(super) explorer: bool,
    pub(super) anthropic_start: bool,
    pub(super) settings: &'a settings::Settings,
    pub(super) tool_selection: &'a tool_selection::Selection,
    pub(super) sdk_main_agent: &'a RwLock<Option<Option<SessionAgent>>>,
    pub(super) session_agent: &'a Option<SessionAgent>,
    pub(super) base_tools: &'a [Box<dyn noa_code_core::Tool>],
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) brief_tool: &'a Option<brief::SendUserMessage>,
    pub(super) background: &'a background_tasks::Tasks,
    pub(super) mcp_connections: &'a mcp::Connections,
}

impl ToolSpecs<'_> {
    pub(super) fn specs(&self) -> impl Iterator<Item = noa_code_core::ToolSpec> + '_ {
        let offer_web_tools = !self.explorer && self.anthropic_start;
        let web_search =
            offer_web_tools && providers::configured_web_search_available(self.settings);
        let launch_selection = self.tool_selection;
        let permission_rules = &self.settings.permissions;
        let mut selection = tool_selection::Selection::defaults();
        if let Some(agent) = self
            .sdk_main_agent
            .read()
            .expect("SDK main agent")
            .as_ref()
            .unwrap_or(self.session_agent)
            .as_ref()
        {
            selection.restrict(agent).expect("validated agent tools");
        }
        context_view::available_specs(self.base_tools)
            .chain(
                self.ide_session
                    .iter()
                    .flat_map(ide::Session::tools)
                    .filter(|tool| tool.available())
                    .map(|tool| tool.spec()),
            )
            .chain(self.brief_tool.iter().map(noa_code_core::Tool::spec))
            .chain(
                web_kinds(self.settings)
                    .filter(move |kind| {
                        offer_web_tools && (*kind != noa_code_tools::WebTool::Search || web_search)
                    })
                    .map(web_tools::spec),
            )
            .chain(
                self.background
                    .schedules()
                    .tools()
                    .filter(|tool| tool.available())
                    .map(|tool| tool.spec()),
            )
            .chain(
                self.mcp_connections
                    .model_tools()
                    .into_iter()
                    .filter(|tool| tool.available())
                    .map(|tool| tool.spec()),
            )
            .filter(move |spec| {
                launch_selection.permits(&spec.name)
                    && selection.permits(&spec.name)
                    && permission_rules.permits_tool(&spec.name)
            })
    }
}

fn attach_powershell_tool(
    shell: noa_code_tools::Bash,
    settings: &settings::Settings,
    approve: Approval,
    permission_rules: &Arc<noa_code_tools::PermissionRules>,
    tools: &mut Vec<Box<dyn noa_code_core::Tool>>,
) -> noa_code_tools::Bash {
    if !settings.powershell_tool_enabled() {
        return shell;
    }
    let powershell = noa_code_tools::PowerShell::new(approve, permission_rules.clone());
    tools.push(Box::new(powershell.clone()));
    if settings.default_shell() == settings::DefaultShell::PowerShell {
        shell.with_default_powershell(powershell)
    } else {
        shell
    }
}
