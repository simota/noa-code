use std::ffi::OsString;
use std::io::{self};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use noa_code_agent::SessionConfig;
use noa_code_noa::AgentState;
use noa_code_tools::ClaudePermissionMode;

use super::arguments::LaunchOptions;
use super::options::LaunchCli;
use crate::background_tasks::Tasks;
use crate::conversation::show_tasks;
use crate::first_routing::{clear_before_routing, first_routing_task};
use crate::goal_command::{GoalAction, apply_goal, local_goal};
use crate::launch_model::{configure_initial_model, local_model, resolve_execution_model};
use crate::mcp::Connections;
use crate::plugin_reload::PluginReload;
use crate::print_input::Stream;
use crate::print_notices::{reload_skills_notice, show_company_announcement};
use crate::prompt_turn::PromptTurn;
use crate::providers::Api;
use crate::providers::{Backend, SelectedModel};
use crate::review::comparison::Workspace;
use crate::run_exit::{fail, fail_run, prompt_input_exit};
use crate::runtime::{Terminal, TurnInterrupt};
use crate::sdk_hooks::EndReason;
use crate::sdk_hooks::StartFeedback;
use crate::session_start::SessionStart;
use crate::sessions::ConversationState;
use crate::settings::DirectorySettings;
use crate::startup_input::apply_session_start_feedback;
use crate::tui::Task;
use crate::usage_view::Pricing;
use crate::{
    auto_permission, background_tasks, config_controls, context_view, doctor, goal, ide,
    import_config, mcp, model_controls, output_styles, permission_controls, print_input, providers,
    routing, runtime, sdk_hooks, settings, setup_wizards, shell_mode, side_questions,
    statusline_setup, tui, usage_view, workers, workflows, workspace_move,
};

pub(super) struct ExecutionModelContext<'a, 'b, 'c> {
    pub(super) options: &'a LaunchOptions,
    pub(super) advisor_enabled: bool,
    pub(super) background: &'a Tasks,
    pub(super) background_shell: bool,
    pub(super) cli: &'a LaunchCli,
    pub(super) command_model: &'a mut Option<String>,
    pub(super) composer: &'a mut Option<tui::Composer>,
    pub(super) config_controls: &'a mut config_controls::Controls<'b>,
    pub(super) context_files: &'a noa_code_tools::ContextFiles,
    pub(super) cwd: &'a PathBuf,
    pub(super) defer_initial_prompt: bool,
    pub(super) diff_workspace: &'a Option<Arc<Workspace>>,
    pub(super) directories: &'a DirectorySettings,
    pub(super) first_session_id: &'a Option<String>,
    pub(super) ide_session: &'a Option<ide::Session>,
    pub(super) initial_draft: &'a mut Option<String>,
    pub(super) launch_directories: &'a Vec<(PathBuf, PathBuf)>,
    pub(super) mcp_connections: &'a Connections,
    pub(super) model: Option<String>,
    pub(super) model_controls: &'a mut model_controls::Controls<'c>,
    pub(super) model_menu: model_controls::Environment,
    pub(super) permission_controls: &'a permission_controls::Controls,
    pub(super) permission_rules: &'a Arc<noa_code_tools::PermissionRules>,
    pub(super) plugin_reload: &'a PluginReload<'a>,
    pub(super) plugins: &'a Arc<[noa_code_tools::LocalPlugin]>,
    pub(super) pricing: &'a Pricing,
    pub(super) prompt_checks: &'a sdk_hooks::PromptChecks<'a>,
    pub(super) recover_workspace: bool,
    pub(super) respond_to_bash_commands: bool,
    pub(super) resume_options: &'a Vec<OsString>,
    pub(super) routed_prompt_check: &'a mut Option<sdk_hooks::Check>,
    pub(super) routing_state: &'a mut ConversationState,
    pub(super) save_next: bool,
    pub(super) saved_config: Option<&'a SessionConfig>,
    pub(super) session_end: &'a mut Option<(PathBuf, DirectorySettings, EndReason)>,
    pub(super) settings: &'a settings::Settings,
    pub(super) shell_tool: &'a Option<noa_code_tools::Bash>,
    pub(super) start: &'a SessionStart<'a>,
    pub(super) startup_feedback: &'a mut StartFeedback,
    pub(super) status_worktree: &'a Option<tui::StatusWorktree>,
    pub(super) stream: &'a mut Option<Stream>,
    pub(super) styles: &'a output_styles::Styles<'a>,
    pub(super) system: &'a String,
    pub(super) task: &'a mut Option<Task>,
    pub(super) terminal: &'a mut Terminal,
    pub(super) use_routing: bool,
}

pub(super) async fn choose_execution_model(
    context: ExecutionModelContext<'_, '_, '_>,
) -> Result<(SelectedModel, bool, Api), ExitCode> {
    let ExecutionModelContext {
        options,
        advisor_enabled,
        background,
        background_shell,
        cli,
        command_model,
        mut composer,
        config_controls,
        context_files,
        cwd,
        defer_initial_prompt,
        diff_workspace,
        directories,
        first_session_id,
        ide_session,
        initial_draft,
        launch_directories,
        mcp_connections,
        model,
        model_controls,
        model_menu,
        permission_controls,
        permission_rules,
        plugin_reload,
        plugins,
        pricing,
        prompt_checks,
        recover_workspace,
        respond_to_bash_commands,
        resume_options,
        routed_prompt_check,
        mut routing_state,
        save_next,
        saved_config,
        session_end,
        settings,
        shell_tool,
        start,
        startup_feedback,
        status_worktree,
        stream,
        styles,
        system,
        task,
        terminal,
        use_routing,
    } = context;
    let LaunchOptions {
        automatic_storage,
        bare,
        ref claude_config,
        ref credential_socket,
        explorer,
        interactive,
        interactive_terminal,
        move_session,
        no_compaction,
        print,
        provider,
        ref requested_effort,
        restricted,
        rich,
        safe_mode,
        slash_commands,
        streamed_input,
        ..
    } = *options;
    let (selection, compaction, api) = if use_routing {
        apply_session_start_feedback(
            std::mem::take(startup_feedback),
            terminal,
            &mut routing_state.journal,
            context_files,
        );
        if slash_commands
            && let Some(argument) = task.as_ref().and_then(|task| tui::copy_command(&task.text))
        {
            if let Err(error) = tui::copy::run(&[], argument, cwd, rich, None) {
                return Err(fail(&error.to_string()));
            }
            *task = None;
        }
        if slash_commands
            && let Some(question) = task
                .as_ref()
                .and_then(|task| tui::side_question(&task.text))
        {
            println!(
                "{}",
                if question.is_empty() {
                    side_questions::USAGE
                } else {
                    "Send a task to select a model before using this command."
                }
            );
            *task = None;
        }
        if !rich
            && slash_commands
            && let Some(all) = task
                .as_ref()
                .and_then(|task| tui::context_command(&task.text))
        {
            *task = None;
            if let Err(error) = context_view::View::show_before_routing(
                &directories.effective_system(system),
                all,
                None,
            ) {
                return Err(fail(&error.to_string()));
            }
        }
        if !streamed_input
            && slash_commands
            && task
                .as_ref()
                .is_some_and(|task| tui::compact_command(&task.text).is_some())
        {
            *task = None;
            println!("No messages to compact.");
        }
        if !streamed_input
            && slash_commands
            && task
                .as_ref()
                .is_some_and(|task| tui::clear_command(&task.text).is_some())
        {
            if let Err(error) = clear_before_routing(
                terminal,
                (cwd, directories, context_files),
                routing_state,
                save_next,
            )
            .await
            {
                return Err(fail(&format!("cannot prepare session hooks: {error}")));
            }
            *task = None;
        }
        if !streamed_input
            && slash_commands
            && task
                .as_ref()
                .is_some_and(|task| tui::branch_command(&task.text).is_some())
        {
            *task = None;
            eprintln!("Cannot branch conversation: send a task before branching a conversation");
        }
        if !streamed_input
            && slash_commands
            && task
                .as_ref()
                .is_some_and(|task| tui::rewind_command(&task.text).is_some())
        {
            *task = None;
            println!("No prompts to rewind.");
        }
        if rich {
            let mut next = tui::Composer::new(
                "Auto (Jev)".into(),
                permission_controls.name(),
                Vec::new(),
                cwd.clone(),
                context_files.clone(),
            )
            .with_slash_commands(slash_commands, advisor_enabled)
            .with_setup_commands(setup_wizards::listed(settings))
            .with_verbose_output(terminal.verbose_output.clone())
            .with_focus_view(settings.focus_view(cli.verbose))
            .with_terminal_renderer(
                settings
                    .interactive_renderer(terminal.model_diagnostics.as_deref(), slash_commands),
            )
            .with_pull_request_links(
                settings,
                !bare && !safe_mode && !restricted && settings.trusted_workspace_gateway,
            )
            .with_status_worktree(status_worktree.clone())
            .with_agents_shortcut(settings.left_arrow_opens_agents())
            .with_mcp(mcp_connections.clone())
            .with_ide(ide_session.clone())
            .with_directory_settings(directories.clone())
            .with_file_mentions(launch_directories.clone())
            .with_permission_controls(permission_controls.clone());
            next.set_footer_links(terminal.footer_links.clone());
            next.set_diff_workspace(diff_workspace.clone());
            if let Some(draft) = initial_draft.take() {
                next.restore_draft(&draft);
            }
            next.set_background_tasks(background.clone());
            next.bind_recall_recorder(&routing_state.journal);
            if let Err(error) = next.show_session(routing_state, false) {
                return Err(fail(&format!("cannot display startup banner: {error}")));
            }
            *composer = Some(next);
        }
        if interactive_terminal && !print && cli.background_input.is_none() {
            show_company_announcement(settings, composer.as_mut().filter(|_| task.is_none()));
        }
        let mut pending = task.take();
        loop {
            let mut first = if let Some(task) = pending.take() {
                task
            } else {
                match first_routing_task(
                    terminal,
                    composer.as_mut(),
                    (cwd, &mut routing_state),
                    resume_options,
                    context_files,
                    directories,
                    (system, model_controls),
                )
                .await
                {
                    Ok(Some(PromptTurn::Task(task))) => task,
                    Ok(Some(PromptTurn::Background)) => {
                        let (selection, api) =
                            match local_model(None, provider, None, None, model_controls).and_then(
                                |selection| {
                                    selection
                                        .backend
                                        .api_for(Some(settings))
                                        .map(|api| (selection, api))
                                },
                            ) {
                                Ok(prepared) => prepared,
                                Err(error) => return Err(fail_run(terminal, &error)),
                            };
                        break (selection, !no_compaction, api);
                    }
                    Ok(Some(PromptTurn::ShellResponse)) => {
                        unreachable!("shell response follows model selection")
                    }
                    Ok(Some(PromptTurn::Detached(_))) => {
                        unreachable!("session detachment follows model selection")
                    }
                    Ok(None) => return Err(prompt_input_exit(session_end, ExitCode::SUCCESS)),
                    Err(e) => return Err(fail(&e.to_string())),
                }
            };
            if slash_commands
                && !first.has_attachments()
                && let Some(command) = goal::command(&first.text)
                && local_goal(command, settings)
            {
                match apply_goal(command, settings, terminal, routing_state) {
                    Ok(GoalAction::Notice(report)) => println!("{report}"),
                    Ok(GoalAction::Start(_)) => unreachable!("validated local goal command"),
                    Err(error) => return Err(fail(&error.to_string())),
                }
                continue;
            }
            if interactive
                && slash_commands
                && !first.has_attachments()
                && let Some(argument) = tui::export::command(&first.text)
            {
                println!("{}", tui::export::empty_notice(argument));
                continue;
            }
            if interactive
                && slash_commands
                && let Some(all) = tui::context_command(&first.text)
            {
                let capacity = composer
                    .as_ref()
                    .filter(|composer| composer.fullscreen())
                    .map(|_| settings.model_context_window(""));
                if let Err(error) = context_view::View::show_before_routing(
                    &directories.effective_system(system),
                    all,
                    capacity,
                ) {
                    return Err(fail(&error.to_string()));
                }
                continue;
            }
            if interactive
                && slash_commands
                && !first.has_attachments()
                && first.text.trim() == "/status"
            {
                if let Some(composer) = composer.as_ref() {
                    if let Err(error) = composer.show_session(routing_state, true) {
                        return Err(fail(&error.to_string()));
                    }
                } else {
                    println!(
                        "Session status\nWorkspace  {}\nIDE  {}\nModel  Auto (Jev)",
                        tui::safe_text(&cwd.to_string_lossy()),
                        ide::status(ide_session.as_ref())
                    );
                }
                continue;
            }
            if interactive
                && slash_commands
                && !first.has_attachments()
                && plugin_reload.local_doctor(&first.text)
            {
                println!(
                    "{}",
                    plugin_reload
                        .doctor_report(
                            &first.text,
                            &routing_state.history.0,
                            mcp_connections,
                            doctor::UsageSource::Journal(&routing_state.journal),
                        )
                        .text
                );
                if plugin_reload.doctor_enabled && doctor::command(&first.text) {
                    println!();
                    if let Err(error) = context_view::View::show_before_routing(
                        &directories.effective_system(system),
                        false,
                        None,
                    ) {
                        return Err(fail(&error.to_string()));
                    }
                    plugin_reload.offer_doctor_repairs(rich, permission_controls);
                }
                continue;
            }
            if interactive
                && slash_commands
                && !first.has_attachments()
                && let Some(args) = import_config::command(&first.text)
            {
                import_config::interactive(args, cwd, rich).await;
                continue;
            }
            if interactive && let Some(command) = first.shell_command() {
                let mut input = directories.start_input(cwd);
                input["permission_mode"] = serde_json::json!(
                    permission_controls
                        .active_mode()
                        .unwrap_or(ClaudePermissionMode::Manual)
                        .name()
                );
                let shell = sdk_hooks::MainShell {
                    directories: directories.clone(),
                    input,
                    sdk: None,
                };
                let shell_background =
                    (background_shell && composer.is_some()).then_some(background);
                let respond = match Box::pin(shell_mode::run(
                    command,
                    shell_tool.clone(),
                    &noa_code_core::ToolContext { cwd: cwd.clone() },
                    shell,
                    (&mut routing_state, terminal.file_read_state.clone()),
                    composer.as_mut(),
                    (respond_to_bash_commands, shell_background),
                ))
                .await
                {
                    Ok(respond) => respond,
                    Err(error) => return Err(fail(&error.to_string())),
                };
                if !respond {
                    continue;
                }
                let (selection, api) = match local_model(None, provider, None, None, model_controls)
                    .and_then(|selection| {
                        selection
                            .backend
                            .api_for(Some(settings))
                            .map(|api| (selection, api))
                    }) {
                    Ok(prepared) => prepared,
                    Err(error) => return Err(fail_run(terminal, &error)),
                };
                break (selection, !no_compaction, api);
            }
            if slash_commands && let Some(argument) = tui::color_command(&first.text) {
                match tui::apply_color(&mut routing_state.journal, argument) {
                    Ok(report) => println!("{report}"),
                    Err(error) => return Err(fail(&error.to_string())),
                }
                continue;
            }
            if slash_commands && let Some(command) = usage_view::command(&first.text) {
                if let Err(error) = usage_view::show_interactive(
                    pricing,
                    command,
                    ("", &routing_state.journal),
                    settings.prompt_cache_ttl(),
                    (
                        rich,
                        composer.as_ref().is_some_and(tui::Composer::fullscreen),
                    ),
                    None,
                    |_| false,
                )
                .await
                {
                    return Err(fail(&error.to_string()));
                }
                continue;
            }
            if slash_commands && let Some(path) = tui::cd_command(&first.text) {
                match workspace_move::confirm(cwd, permission_rules, path, rich) {
                    Ok(Some(target)) => {
                        match workspace_move::command(
                            &target,
                            None,
                            resume_options,
                            &context_files.explicit_workspace_directories(),
                            automatic_storage,
                        ) {
                            Ok(mut command) => {
                                routing_state.carry_visited_transcripts(&mut command);
                                if let Some(backend) = provider {
                                    command.args(["--provider", backend.name()]);
                                }
                                if automatic_storage && let Some(id) = &first_session_id {
                                    command.args(["--session-id", id]);
                                }
                                background.cancel_and_wait().await;
                                let extra_body = (provider != Some(Backend::Openai)).then(|| {
                                    providers::extra_body_before_model_selection(settings)
                                });
                                return Err(workspace_move::exec(command, &target, extra_body)
                                    .await
                                    .map_or_else(
                                        |error| {
                                            fail(&format!(
                                                "cannot change working directory: {error}"
                                            ))
                                        },
                                        |()| ExitCode::SUCCESS,
                                    ));
                            }
                            Err(error) => eprintln!("Cannot change working directory: {error}"),
                        }
                    }
                    Ok(None) => {}
                    Err(error) => eprintln!("Cannot change working directory: {error}"),
                }
                continue;
            }
            if slash_commands && let Some(argument) = config_controls::command(&first.text) {
                let thinking_lock =
                    model_controls.thinking_lock(provider.unwrap_or(Backend::Anthropic), None);
                let has_history = !routing_state.history.0.is_empty();
                config_controls
                    .set_fullscreen(composer.as_ref().is_some_and(tui::Composer::fullscreen));
                if let Err(error) = plugin_reload
                    .show_config(
                        config_controls,
                        argument,
                        (rich, has_history),
                        ("Auto", thinking_lock),
                        async |name| {
                            configure_initial_model(
                                model_controls,
                                (None, provider, None),
                                command_model,
                                model_menu,
                                name,
                            )
                            .await
                            .0
                        },
                    )
                    .await
                {
                    return Err(fail(&error.to_string()));
                }
                if command_model.is_some() {
                    let (selection, api) = match local_model(
                        None,
                        provider,
                        None,
                        command_model.as_deref(),
                        model_controls,
                    )
                    .and_then(|selection| {
                        selection
                            .backend
                            .api_for(Some(settings))
                            .map(|api| (selection, api))
                    }) {
                        Ok(prepared) => prepared,
                        Err(error) => return Err(fail_run(terminal, &error)),
                    };
                    break (selection, !no_compaction, api);
                }
                continue;
            }
            if slash_commands
                && !first.has_attachments()
                && let Some(argument) = statusline_setup::command(&first.text)
            {
                statusline_setup::run(argument, claude_config.as_deref(), rich, || {
                    auto_permission::policy_client(
                        settings,
                        provider.unwrap_or(Backend::Anthropic),
                        model.as_deref(),
                        None,
                    )
                })
                .await;
                continue;
            }
            if slash_commands
                && !first.has_attachments()
                && let Some(platform) = setup_wizards::command(&first.text)
            {
                setup_wizards::run(platform, settings, claude_config.as_deref(), rich).await;
                continue;
            }
            if slash_commands && auto_permission::setup::command(&first.text) {
                permission_controls
                    .setup_auto_mode(
                        cwd,
                        &routing_state.history.0,
                        (
                            provider.unwrap_or(Backend::Anthropic),
                            model.as_deref(),
                            None,
                        ),
                        rich,
                    )
                    .await;
                continue;
            }
            if slash_commands
                && let Some(command) = permission_controls::Command::parse(&first.text)
            {
                match command.run(
                    permission_controls,
                    cwd,
                    (context_files, directories),
                    rich,
                    &settings.wheel_preferences(),
                ) {
                    Ok(Some(description)) => first = tui::Task::new(description.into_owned()),
                    Ok(None) => continue,
                    Err(error) => return Err(fail(&error.to_string())),
                }
            }
            if slash_commands && !first.has_attachments() && first.text.trim() == "/skills" {
                println!(
                    "{}",
                    tui::skills_report(context_files, mcp_connections, None)
                );
                continue;
            }
            if slash_commands
                && !first.has_attachments()
                && let Some(command) = mcp::SlashCommand::parse(&first.text)
            {
                if let Err(error) = command
                    .run(mcp_connections, rich, interactive_terminal)
                    .await
                {
                    return Err(fail(&error.to_string()));
                }
                continue;
            }
            if slash_commands && !first.has_attachments() && ide::command(&first.text) {
                let report = terminal.ide_report(cwd, rich, interactive_terminal).await;
                if !report.is_empty() {
                    println!("{report}");
                }
                continue;
            }
            if slash_commands
                && let Some(report) = reload_skills_notice(&first.text, context_files)
                    .or_else(|| styles.notice(&first.text))
            {
                println!("{report}");
                continue;
            }
            if slash_commands
                && first.scheduled.is_none()
                && !first.has_attachments()
                && let Some(report) = plugin_reload
                    .slash_notice(
                        &first.text,
                        rich,
                        !routing_state.history.0.is_empty(),
                        first.typed_plugin_install(),
                    )
                    .await
            {
                if !report.is_empty() {
                    println!("{report}");
                }
                continue;
            }
            if slash_commands
                && first.scheduled.is_none()
                && !first.has_attachments()
                && let Some(report) = plugin_reload
                    .notice(&first.text, !routing_state.history.0.is_empty())
                    .await
            {
                println!("{report}");
                continue;
            }
            if slash_commands && let Some(command) = background_tasks::Command::parse(&first.text) {
                show_tasks(background, command);
                continue;
            }
            if slash_commands && let Some(command) = workflows::runtime::Command::parse(&first.text)
            {
                let report = workflows::runtime::WorkflowRegistry::default().render_command(
                    command,
                    cwd,
                    (
                        plugin_reload.config,
                        plugins,
                        settings.trusts_project_workflows(),
                    ),
                    settings.workflows_disabled(),
                );
                if !report.is_empty() {
                    println!("{}", tui::safe_text(&report));
                }
                continue;
            }
            if slash_commands && let Some(command) = model_controls::Command::parse(&first.text) {
                let mut selection = match local_model(None, provider, None, None, model_controls) {
                    Ok(selection) => selection,
                    Err(error) => return Err(fail(&error)),
                };
                match model_controls.command(command, model_menu, &selection) {
                    Ok(model_controls::Action::Notice(report)) => println!("{report}"),
                    Ok(model_controls::Action::AutoCompact(window)) => {
                        println!(
                            "{}",
                            model_controls.set_auto_compact_window(&selection, window)
                        );
                    }
                    Ok(model_controls::Action::Change(choice)) => {
                        let prepared = match model_controls
                            .prepare_change(command, &selection, &choice, None, model_menu)
                            .await
                        {
                            Ok(prepared) => prepared,
                            Err(report) => {
                                println!("{report}");
                                continue;
                            }
                        };
                        let explicit_model = choice.model.is_some();
                        let report = model_controls.accept(choice, &mut selection);
                        println!("{}", model_controls.complete_change(prepared, report).await);
                        if explicit_model {
                            let api = match selection.backend.api_for(Some(settings)) {
                                Ok(api) => api,
                                Err(error) => return Err(fail_run(terminal, &error)),
                            };
                            *command_model = Some(selection.model.clone());
                            break (selection, !no_compaction, api);
                        }
                    }
                    Err(error) => return Err(fail(&error.to_string())),
                }
                continue;
            }
            let check = if defer_initial_prompt {
                let mut input = directories.start_input(cwd);
                input["permission_mode"] = serde_json::json!(
                    permission_controls
                        .active_mode()
                        .unwrap_or(ClaudePermissionMode::Manual)
                        .name()
                );
                if let Some(title) = routing_state.journal.name() {
                    input["session_title"] = serde_json::json!(title);
                }
                let (hooks, host) = stream.as_ref().map_or_else(
                    || (sdk_hooks::Hooks::default(), None),
                    |stream| (stream.hooks().clone(), Some(stream.mcp_host())),
                );
                let interrupt = if streamed_input {
                    Some(TurnInterrupt::protocol())
                } else if interactive_terminal {
                    match TurnInterrupt::start() {
                        Ok(interrupt) => Some(interrupt),
                        Err(error) => {
                            return Err(fail(&format!("cannot listen for an interrupt: {error}")));
                        }
                    }
                } else {
                    None
                };
                let token = interrupt.as_ref().map(TurnInterrupt::token);
                let user_prompt = first.is_user_prompt();
                let _hook_prompt = match first.hook_prompt_id() {
                    Ok(id) => directories.begin_hook_prompt(id, user_prompt),
                    Err(error) => return Err(fail(&error.to_string())),
                };
                let work = prompt_checks.prepare(&hooks, host.as_ref(), &mut first, input, token);
                let result = if let Some(stream) = stream.as_mut() {
                    stream
                        .while_running(
                            work,
                            token.expect("stream interruption token"),
                            &mut io::stdout(),
                            Some((
                                plugin_reload,
                                start
                                    .continuing_snapshot()
                                    .is_some_and(|saved| !saved.messages.is_empty()),
                            )),
                            false,
                            async |_| {
                                print_input::SessionResponse::Ack(Err(
                                    "Checking the first prompt".into()
                                ))
                            },
                        )
                        .await
                } else {
                    work.await
                };
                let check = match result {
                    Ok(check) => check,
                    Err(error) => return Err(fail(&error.to_string())),
                };
                if check.stop.is_some() {
                    let (selection, api) =
                        match local_model(None, provider, None, None, model_controls).and_then(
                            |selection| {
                                selection
                                    .backend
                                    .api_for(Some(settings))
                                    .map(|api| (selection, api))
                            },
                        ) {
                            Ok(prepared) => prepared,
                            Err(error) => return Err(fail_run(terminal, &error)),
                        };
                    *routed_prompt_check = Some(check);
                    *task = Some(first);
                    break (selection, !no_compaction, api);
                }
                Some(check)
            } else {
                None
            };
            if !defer_initial_prompt
                && slash_commands
                && let Err(error) = mcp_connections.expand_prompt(&mut first).await
            {
                eprintln!(
                    "Cannot load MCP prompt: {}",
                    tui::safe_text(&error.to_string())
                );
                continue;
            }
            terminal
                .reporter
                .report(AgentState::Working("Classifying task with Jev"));
            let classification = first.routing_text();
            let selection = routing::select(&classification, provider, model_controls);
            let selection = if interactive_terminal {
                let _interrupt = match TurnInterrupt::start() {
                    Ok(interrupt) => interrupt,
                    Err(error) => {
                        return Err(fail(&format!("cannot listen for an interrupt: {error}")));
                    }
                };
                let interrupt = runtime::active_interrupt().expect("interrupt listener is active");
                let transcript = composer
                    .as_ref()
                    .map(|composer| composer.live_transcript(routing_state, None));
                if let Some(composer) = &mut composer {
                    let _ = composer.prepare_working_status(routing_state, None);
                }
                match tui::while_working(
                    composer.as_mut(),
                    transcript.as_ref(),
                    interrupt.until(selection),
                )
                .await
                {
                    Ok(result) => result,
                    Err(error) => return Err(fail(&error.to_string())),
                }
            } else {
                Some(selection.await)
            };
            match selection {
                Some(Ok((selection, api, route))) => {
                    routing_state.route = Some(route);
                    *routed_prompt_check = check;
                    *task = Some(first);
                    break (selection, !no_compaction, api);
                }
                Some(Err(e)) => return Err(fail(&e)),
                None => {
                    eprintln!("Task classification interrupted. Submit a new prompt to continue.")
                }
            }
        }
    } else {
        let (selection, compaction) = match resolve_execution_model(
            saved_config,
            if move_session || recover_workspace {
                &saved_config
                    .expect("changing an existing session directory")
                    .cwd
            } else {
                cwd
            },
            provider,
            model,
            if saved_config.is_some() || explorer {
                requested_effort.clone()
            } else {
                None
            },
            no_compaction,
        ) {
            Ok(selection) => selection,
            Err(e) => return Err(fail(&e)),
        };
        let api = match match credential_socket {
            Some(path) => workers::credentials(path).await,
            None => selection.backend.api_for(Some(settings)),
        } {
            Ok(api) => api,
            Err(e) => return Err(fail_run(terminal, &e)),
        };
        (selection, compaction, api)
    };
    Ok((selection, compaction, api))
}
