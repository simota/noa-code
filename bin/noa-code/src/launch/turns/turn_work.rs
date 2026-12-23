use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use noa_code_agent::{Observer, SessionConfig, TaskInput};
use noa_code_core::{ModelError, StopReason};
use noa_code_noa::TerminalTab;
use noa_code_tools::hooks::with_bash_activity;

use super::super::options::LaunchCli;
use crate::background_tasks::Tasks;
use crate::compaction_report::{COMPACTION_UNAVAILABLE, CompactionReport, record_compaction};
use crate::mcp::Connections;
use crate::model_controls::Working;
use crate::plugin_reload::PluginReload;
use crate::providers::Api;
use crate::providers::Backend;
use crate::runtime::{Runtime, Terminal, TurnInterrupt};
use crate::sdk_hooks::CompactTrigger;
use crate::session_start::Execution;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::shutdown::Recording;
use crate::startup_input::session_start_input;
use crate::tui::Task;
use crate::tui::notification_channel::NotificationChannel;
use crate::{file_mentions, managed_sessions, mcp, sdk_hooks, session_title, settings, tui};

pub(super) struct TurnWorkContext<'a> {
    pub(super) api: &'a Api,
    pub(super) background: &'a Tasks,
    pub(super) bare: bool,
    pub(super) cli: &'a LaunchCli,
    pub(super) compact: &'a Option<String>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) directories: &'a DirectorySettings,
    pub(super) explorer: bool,
    pub(super) handoff: &'a Option<String>,
    pub(super) interactive: bool,
    pub(super) interactive_terminal: bool,
    pub(super) interrupt: &'a Option<TurnInterrupt>,
    pub(super) launch_directories: &'a Vec<(PathBuf, PathBuf)>,
    pub(super) mcp_background: &'a Option<(Option<Duration>, noa_code_tools::mcp::TaskMode)>,
    pub(super) mcp_connections: &'a Connections,
    pub(super) mcp_dialog: Option<bool>,
    pub(super) notification_channel: NotificationChannel,
    pub(super) permission_host: bool,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) plugin_updates: &'a mut tokio::task::JoinSet<()>,
    pub(super) pre_tokens: Option<u64>,
    pub(super) print: bool,
    pub(super) prompt_checks: &'a sdk_hooks::PromptChecks<'a>,
    pub(super) prompt_hooks: &'a Option<(sdk_hooks::Hooks, Option<mcp::sdk::Host>)>,
    pub(super) provider: Backend,
    pub(super) recording: &'a Recording,
    pub(super) restricted: bool,
    pub(super) resume_turn: &'a mut Option<Task>,
    pub(super) resuming_interrupted_turn: bool,
    pub(super) routed_prompt_check: &'a mut Option<sdk_hooks::Check>,
    pub(super) runtime: &'a Runtime,
    pub(super) safe_mode: bool,
    pub(super) schedule_plugin_update: &'a mut bool,
    pub(super) session_config: &'a SessionConfig,
    pub(super) settings: &'a settings::Settings,
    pub(super) shell_tool: &'a Option<noa_code_tools::Bash>,
    pub(super) slash_commands: bool,
    pub(super) state: &'a mut ConversationState,
    pub(super) streamed_input: bool,
    pub(super) task: &'a mut Option<tui::Task>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) turn_model: &'a Working<'a, 'a>,
    pub(super) ultrathink_enabled: bool,
}

pub(super) async fn run_turn_work(context: TurnWorkContext<'_>) -> Execution {
    let TurnWorkContext {
        api,
        background,
        bare,
        cli,
        compact,
        context_files,
        cwd,
        directories,
        explorer,
        handoff,
        interactive,
        interactive_terminal,
        interrupt,
        launch_directories,
        mcp_background,
        mcp_connections,
        mcp_dialog,
        notification_channel,
        permission_host,
        permission_rules,
        plugin_reload,
        plugin_updates,
        pre_tokens,
        print,
        prompt_checks,
        prompt_hooks,
        provider,
        recording,
        restricted,
        resume_turn,
        resuming_interrupted_turn,
        routed_prompt_check,
        runtime,
        safe_mode,
        schedule_plugin_update,
        session_config,
        settings,
        shell_tool,
        slash_commands,
        state,
        streamed_input,
        task,
        terminal,
        turn_model,
        ultrathink_enabled,
    } = context;
    TerminalTab::set_working_progress(true);
    if let Some(focus) = compact.as_deref() {
        if settings.compaction_disabled() {
            return Execution::Compaction(Ok(CompactionReport::Blocked(
                COMPACTION_UNAVAILABLE.into(),
            )));
        }
        let result = runtime
            .compact_conversation(&state.history, &mut state.journal, focus, terminal)
            .await;
        let report = record_compaction(result, state);
        if matches!(report, Ok(CompactionReport::Compacted)) {
            terminal.clear_context_usage();
            if let Some(output) = &mut terminal.structured_output {
                output.compact_boundary("manual", pre_tokens);
            }
            let summary = state
                .journal
                .compaction()
                .expect("recorded compaction")
                .summary()
                .to_owned();
            terminal
                .after_compaction(
                    CompactTrigger::Manual,
                    &summary,
                    interrupt.as_ref().map(TurnInterrupt::token),
                    Some(&mut state.journal),
                )
                .await;
        }
        Execution::Compaction(report)
    } else {
        if let Some(prompt) = task.as_mut()
            && let Some((hooks, host)) = prompt_hooks
        {
            let check = if let Some(check) = routed_prompt_check.take() {
                check
            } else {
                let id = terminal
                    .structured_output
                    .as_ref()
                    .map(|output| output.session_id().to_owned())
                    .or_else(|| directories.session_id())
                    .expect("prompt hooks have a session ID");
                let input = session_start_input(
                    &id,
                    cwd,
                    &state.journal,
                    &runtime.permissions,
                    session_config,
                );
                let token = interrupt.as_ref().map(TurnInterrupt::token);
                match prompt_checks
                    .prepare(hooks, host.as_ref(), prompt, input, token)
                    .await
                {
                    Ok(check) => check,
                    Err(error) => {
                        return Execution::Task(Err(ModelError::Protocol(error.to_string())));
                    }
                }
            };
            if let Some(title) = &check.title
                && check.stop.as_ref().is_none_or(|stop| stop.keep_prompt)
                && let Err(error) = state.journal.rename(title)
            {
                eprintln!("UserPromptSubmit could not set the session title: {error}");
            }
            if let Some(stop) = check.stop {
                let uuid = terminal.structured_output.as_mut().and_then(|output| {
                    output.discard_input_replay();
                    output.input_uuid().map(str::to_owned)
                });
                if stop.keep_prompt {
                    if let Err(error) = state
                        .journal
                        .record_mcp_skill_manifests(mcp_connections.held_skills.snapshot())
                    {
                        return Execution::Task(Err(ModelError::Protocol(error.to_string())));
                    }
                    state.journal.set_next_task(Some(TaskInput {
                        text: prompt.text.clone(),
                        findings: prompt.findings.clone(),
                        handoff: None,
                        checkpoint: None,
                        message_uuid: uuid,
                        turn_effort: None,
                        invoked_skills: prompt.invoked_skill_bodies(),
                    }));
                    let (messages, previous_stop) = &mut state.history;
                    match runtime.agent.keep_stopped_prompt(
                        prompt.prompt(handoff.as_deref()),
                        messages,
                        previous_stop.as_ref(),
                        &mut *terminal,
                        &mut state.journal,
                    ) {
                        Ok(stop) => *previous_stop = Some(stop),
                        Err(error) => return Execution::Task(Err(error)),
                    }
                }
                return Execution::PromptHook(stop, check.events);
            }
            for event in check.events {
                terminal.on_tool_notice(event);
            }
            if let Some(output) = terminal.structured_output.as_mut()
                && let Err(error) = output.replay_input()
            {
                return Execution::Task(Err(ModelError::Protocol(error.to_string())));
            }
            prompt.add_submit_context(check.context);
            if interactive {
                mcp_connections.attach_resources(prompt).await;
            }
        }
        if let Some(task) = task.as_mut() {
            if slash_commands
                && let Err(error) =
                    task.expand_builtin_prompt(settings, terminal.model_diagnostics.as_deref())
            {
                return Execution::Task(Err(ModelError::Protocol(error.to_string())));
            }
            if task.scheduled.is_none()
                && let Some(ide) = &terminal.ide
            {
                ide.attach(task, cwd);
            }
            file_mentions::attach(
                task,
                cwd,
                permission_rules,
                launch_directories,
                (&state.history.0, state.journal.compaction()),
                runtime.agent.file_instructions.as_deref(),
                settings.file_mentions_disabled(),
            )
            .await;
        }
        if !explorer
            && !bare
            && !safe_mode
            && !restricted
            && !settings.terminal_title_disabled()
            && !settings
                .model_environment("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC")
                .is_some_and(|value| !value.is_empty())
            && (interactive_terminal && !print
                || streamed_input
                    && (cli.background_input.is_some()
                        || permission_host
                        || std::env::var("CLAUDE_CODE_ENTRYPOINT")
                            .is_ok_and(|entry| entry == "sdk" || entry.starts_with("sdk-"))))
            && state.journal.name().is_none()
            && let Ok(model) = settings.hook_model(provider, None, &session_config.model)
        {
            let mut title = session_title::Turn::new(
                provider,
                api.clone(),
                model,
                state.journal.usage_recorder(),
                background.clone(),
            );
            if state.history.0.is_empty()
                && state.journal.context().generated_title.is_none()
                && let Some(task) = task.as_ref().filter(|task| task.is_user_prompt())
            {
                title.start(&task.text);
            }
            terminal.session_title = Some(title);
        }
        let new_task = task.is_some();
        if let Some(task) = task.as_mut().or(resume_turn.as_mut()) {
            turn_model.use_skill_model(task.skill_models());
            let guard = terminal
                .tool_hooks
                .as_ref()
                .map(|hooks| hooks as &dyn noa_code_tools::SkillShellGuard);
            let render = task.render_skill_shell(
                shell_tool.as_ref(),
                (directories, context_files),
                &runtime.agent.cx,
                guard,
            );
            let rendered = if let Some(interrupt) = interrupt.as_ref().map(TurnInterrupt::token) {
                let Some(rendered) = interrupt.until(render).await else {
                    return Execution::PromptHook(sdk_hooks::interrupted_prompt(), Vec::new());
                };
                rendered
            } else {
                render.await
            };
            if let Err(failure) = rendered {
                return Execution::SkillShellFailed(failure);
            }
            if new_task && let Some(monitors) = &plugin_reload.monitors {
                for name in task.invoked_skill_names() {
                    Box::pin(monitors.skill_invoked(name)).await;
                }
            }
            for permissions in task.skill_permissions() {
                if let Some(hooks) = permissions.hooks() {
                    directories.register_skill_hooks(
                        hooks,
                        noa_code_tools::project_root(cwd),
                        Some(cwd),
                    );
                }
            }
            let (messages, failed) = directories.take_results();
            if failed > 0 {
                eprintln!("DirectoryAdded hooks failed ({failed}).");
            }
            task.add_hook_context(messages);
        }
        if let Some(task) = task.as_mut() {
            if ultrathink_enabled && task.ultrathink() {
                task.attach_ultrathink();
            }
            if let Some(effort) = task.skill_effort() {
                turn_model.apply_skill_effort(effort);
            }
        }
        if *schedule_plugin_update && task.as_ref().is_some_and(|task| task.scheduled.is_none()) {
            *schedule_plugin_update = false;
            let delay = managed_sessions::random_session_id()
                .ok()
                .and_then(|id| u64::from_str_radix(id.rsplit_once('-')?.1, 16).ok())
                .map_or(600_000, |sample| sample % 600_001);
            plugin_reload
                .schedule_auto_update(plugin_updates, std::time::Duration::from_millis(delay));
        }
        if let Err(error) = state
            .journal
            .record_mcp_skill_manifests(mcp_connections.held_skills.snapshot())
        {
            return Execution::Task(Err(ModelError::Protocol(error.to_string())));
        }
        let tracked_turn = state
            .journal
            .path()
            .filter(|_| print)
            .and_then(|path| recording.begin(path));
        let mut history = std::mem::take(&mut state.history);
        if task.is_some()
            || terminal.goal.wakeup_pending()
            || background.can_wake(history.1.as_ref())
        {
            terminal.prepare_async_hook_context(directories.hook_prompt_id().as_deref());
        }
        if resuming_interrupted_turn {
            history.1 = Some(StopReason::Continue);
        }
        let mcp_background = mcp_background.map(|(delay, mode)| {
            let storage = if mode == noa_code_tools::mcp::TaskMode::Background {
                match mcp::tasks::Store::for_session(&state.journal) {
                    Ok(storage) => storage,
                    Err(error) => {
                        eprintln!("Cannot locate MCP task storage: {error}");
                        None
                    }
                }
            } else {
                None
            };
            Arc::new(background.mcp_background_calls(delay, mode, storage))
        });
        Execution::Task(
            with_bash_activity(
                tracked_turn.as_ref().map(|turn| turn.activity.clone()),
                mcp::elicitation::with_terminal(
                    mcp_dialog,
                    notification_channel,
                    noa_code_tools::mcp::BackgroundCalls::scope(
                        mcp_background,
                        Box::pin(runtime.run_turn(
                            task.as_ref().or(resume_turn.as_ref()),
                            handoff.as_deref(),
                            history,
                            terminal,
                            &mut state.journal,
                        )),
                    ),
                ),
            )
            .await,
        )
    }
}
