use std::ffi::OsString;
use std::io;
use std::path::Path;

use noa_code_noa::AgentState;
use noa_code_tools::ClaudePermissionMode;

use crate::approval_dialog::{approve_action, approve_action_tui};
use crate::conversation::{background_prompt, idle_background, show_tasks};
use crate::prompt_loop::choose_session_thinking;
use crate::prompt_turn::{PromptTurn, channel_task};
use crate::providers::Backend;
use crate::runtime::{Terminal, read_task};
use crate::sdk_hooks::EndReason;
use crate::session_resume::{attach_command, choose_resume_session, resume_saved_session};
use crate::settings::DirectorySettings;
use crate::startup_input::apply_session_start_feedback;
use crate::{
    auto_permission, background_sessions, background_tasks, config_controls, context_view, doctor,
    ide, import_config, mcp, model_controls, permission_controls, plugins, recap, runtime,
    scheduled_tasks, sdk_hooks, sessions, settings, setup_wizards, shell_mode, side_questions,
    statusline_setup, tui, usage_view,
};

pub(crate) async fn first_routing_task(
    terminal: &mut Terminal,
    composer: Option<&mut tui::Composer>,
    (cwd, state): (&Path, &mut sessions::ConversationState),
    resume_options: &[OsString],
    context_files: &noa_code_tools::ContextFiles,
    directories: &DirectorySettings,
    (system, model_controls): (&str, &model_controls::Controls<'_>),
) -> io::Result<Option<PromptTurn>> {
    const NEED_TASK: &str = "Send a task to select a model before using this command.";
    let Some(composer) = composer else {
        loop {
            if let Some(task) =
                channel_task(terminal.plain.has_queued_input(), terminal, state).await?
            {
                return Ok(Some(task));
            }
            if idle_background(terminal, state, approve_action)? {
                return Ok(Some(PromptTurn::Background));
            }
            terminal
                .plain
                .prepare_history(state, cwd, model_controls.settings);
            let can_fire = scheduled_tasks::can_fire(state.history.1.as_ref());
            let task = match read_task(terminal, directories, context_files, None, can_fire)? {
                Some(runtime::PlainInput::Task(task)) => task,
                Some(runtime::PlainInput::FileNotice) => {
                    tui::show_file_notices(directories);
                    continue;
                }
                Some(runtime::PlainInput::Background) => continue,
                Some(runtime::PlainInput::IdleDeadline) => {
                    unreachable!("routing has no cached request")
                }
                None => return Ok(None),
            };
            if task.has_images() {
                return Ok(Some(PromptTurn::Task(tui::Task::from_terminal_draft(task))));
            }
            let typed_git_install = task.typed_plugin_install_prefix();
            let task = task.text;
            if terminal.slash_commands && plugins::slash_command(&task).is_some() {
                let task = if typed_git_install {
                    tui::Task::from_terminal(task)
                } else {
                    tui::Task::new(task)
                };
                return Ok(Some(PromptTurn::Task(task)));
            }
            if !terminal.slash_commands || shell_mode::command(&task).is_some() {
                return Ok(Some(PromptTurn::Task(tui::Task::from_terminal(task))));
            }
            if tui::keybindings::command(&task) {
                tui::keybindings::open_config();
                continue;
            }
            if tui::terminal_setup::command(&task) {
                tui::terminal_setup::run();
                continue;
            }
            if background_prompt(&task).is_some() || tui::split_command(&task).0 == "/subtask" {
                println!("{NEED_TASK}");
                continue;
            }
            if let Some(notice) = tui::agents_notice(&task) {
                println!("{notice}");
                continue;
            }
            if tui::hook_browser::command(&task) {
                tui::hook_browser::open(directories, false)?;
                continue;
            }
            if tui::memory::command(&task) {
                tui::memory::run(
                    directories,
                    &context_files.explicit_workspace_directories(),
                    false,
                );
                continue;
            }
            if let Some(command) = background_tasks::Command::parse(&task) {
                show_tasks(&terminal.background, command);
                continue;
            }
            if model_controls::Command::parse(&task).is_some()
                || mcp::SlashCommand::parse(&task).is_some()
                || ide::command(&task)
                || doctor::command(&task)
                || doctor::skill_command(&task)
                || import_config::is_command(&task)
                || permission_controls::Command::parse(&task).is_some()
                || auto_permission::setup::command(&task)
                || statusline_setup::command(&task).is_some()
                || setup_wizards::command(&task).is_some()
                || config_controls::command(&task).is_some()
                || tui::cd_command(&task).is_some()
                || plugins::slash_command(&task).is_some()
            {
                return Ok(Some(PromptTurn::Task(tui::Task::new(task))));
            }
            if tui::clear_command(&task).is_some() {
                clear_before_routing(terminal, (cwd, directories, context_files), state, false)
                    .await?;
                continue;
            }
            if let Some(argument) = tui::color_command(&task) {
                println!("{}", tui::apply_color(&mut state.journal, argument)?);
                continue;
            }
            if tui::branch_command(&task).is_some() {
                println!("{NEED_TASK}");
                continue;
            }
            if tui::rewind_command(&task).is_some() {
                println!("No prompts to rewind.");
                continue;
            }
            if tui::compact_command(&task).is_some() {
                println!("No messages to compact.");
                continue;
            }
            if let Some(all) = tui::context_command(&task) {
                context_view::View::show_before_routing(
                    &directories.effective_system(system),
                    all,
                    None,
                )?;
                continue;
            }
            if let Some(command) = usage_view::command(&task) {
                usage_view::show_interactive(
                    &terminal.background.spend().pricing(),
                    command,
                    ("", &state.journal),
                    model_controls.settings.prompt_cache_ttl(),
                    (false, false),
                    None,
                    |_| false,
                )
                .await?;
                continue;
            }
            if recap::command(&task) {
                println!(
                    "{}",
                    if state.history.0.is_empty() {
                        recap::EMPTY
                    } else {
                        NEED_TASK
                    }
                );
                continue;
            }
            if let Some(argument) = tui::copy_command(&task) {
                tui::copy::run(&[], argument, cwd, false, None)?;
                continue;
            }
            if let Some(path) = tui::add_dir_command(&task) {
                tui::add_directory(cwd, context_files, directories, path, false)?;
                continue;
            }
            if let Some(question) = tui::side_question(&task) {
                println!(
                    "{}",
                    if question.is_empty() {
                        side_questions::USAGE
                    } else {
                        NEED_TASK
                    }
                );
                continue;
            }
            if let ("/tui", argument) = tui::split_command(&task) {
                println!("{}", settings::TerminalRenderer::classic_command(argument));
                continue;
            }
            if tui::split_command(&task).0 == "/scroll-speed" {
                println!("{}", tui::transcript::SCROLL_SPEED_REQUIRES_FULLSCREEN);
                continue;
            }
            match task.split_once(' ').unwrap_or((&task, "")) {
                ("/focus", "") => println!("/focus requires an interactive fullscreen terminal."),
                ("/help", topic) => println!(
                    "{}",
                    tui::command_help(topic.trim(), !model_controls.settings.advisor_disabled())
                ),
                ("/diff", "") => tui::show_diff(cwd),
                ("/export", argument) => println!("{}", tui::export::empty_notice(argument.trim())),
                ("/list-agents" | "/peers", query) => mcp::show_peers(terminal.mcp.as_ref(), query),
                ("/review", "") | ("/security-review", "") | ("/save" | "/handoff", _) => {
                    println!("{NEED_TASK}")
                }
                _ => {
                    let mut task = tui::Task::from_terminal(task);
                    if directories.has_prompt_hooks() {
                        return Ok(Some(PromptTurn::Task(task)));
                    }
                    match task.apply_project_skill(context_files) {
                        Ok(()) => return Ok(Some(PromptTurn::Task(task))),
                        Err(error) => eprintln!("Cannot load skill: {error}"),
                    }
                }
            }
        }
    };
    composer.set_status_metadata(tui::StatusMetadata {
        model: ("auto".into(), 0, None),
        project_dir: cwd.to_owned(),
        session_id: directories.current_session_id().unwrap_or_default(),
        generation: directories.hook_session_generation(),
        prompt_id: directories.last_user_prompt_id(),
        provider: String::new(),
        effort: String::new(),
        fast: false,
        thinking: model_controls.thinking().enabled(),
        agent: None,
        pricing: terminal.background.spend().pricing(),
        added_dirs: model_controls.settings.permissions.additional_directories(),
        output_style: "default".into(),
        cache_ttl: model_controls.settings.prompt_cache_ttl(),
        rate_limits: None,
    })?;
    terminal.reporter.report(AgentState::Idle);
    loop {
        if let Some(task) = channel_task(composer.has_queued_input(), terminal, state).await? {
            return Ok(Some(task));
        }
        if idle_background(terminal, state, approve_action_tui)? {
            return Ok(Some(PromptTurn::Background));
        }
        match composer.read_task(state, None, None, &mut terminal.prompt_suggestion)? {
            Some(tui::Input::Agents) => {
                let mode = settings::LaunchMode {
                    bare: resume_options.iter().any(|arg| arg == "--bare"),
                    safe: resume_options.iter().any(|arg| arg == "--safe-mode"),
                    restricted: resume_options.iter().any(|arg| arg == "--restricted"),
                    ..Default::default()
                };
                tui::agent_view::run(
                    None,
                    tui::agent_view::Dispatch::default(),
                    mode,
                    tui::agent_view::Start::Shell,
                )?;
            }
            Some(tui::Input::Background) => continue,
            Some(tui::Input::Peers(query)) => mcp::show_peers(terminal.mcp.as_ref(), &query),
            Some(tui::Input::Thinking) => {
                choose_session_thinking(model_controls, Backend::Anthropic, None)?;
            }
            Some(tui::Input::Task(task)) => {
                if terminal.slash_commands
                    && (background_prompt(&task.text).is_some()
                        || tui::split_command(&task.text).0 == "/subtask")
                {
                    println!("{NEED_TASK}");
                    continue;
                }
                if terminal.slash_commands
                    && let Some(command) = usage_view::command(&task.text)
                {
                    usage_view::show_interactive(
                        &terminal.background.spend().pricing(),
                        command,
                        ("", &state.journal),
                        model_controls.settings.prompt_cache_ttl(),
                        (true, composer.fullscreen()),
                        None,
                        |_| false,
                    )
                    .await?;
                    continue;
                }
                if terminal.slash_commands
                    && let Some(command) = background_tasks::Command::parse(&task.text)
                {
                    show_tasks(&terminal.background, command);
                    continue;
                }
                if terminal.slash_commands
                    && let Some(path) = tui::add_dir_command(&task.text)
                {
                    tui::add_directory(cwd, context_files, directories, path, true)?;
                    continue;
                }
                if terminal.slash_commands
                    && let Some(argument) = tui::copy_command(&task.text)
                {
                    tui::copy::run(&[], argument, cwd, true, None)?;
                    continue;
                }
                if terminal.slash_commands
                    && let Some(argument) = tui::color_command(&task.text)
                {
                    println!("{}", tui::apply_color(&mut state.journal, argument)?);
                    continue;
                }
                if terminal.slash_commands
                    && let Some(question) = tui::side_question(&task.text)
                {
                    println!(
                        "{}",
                        if question.is_empty() {
                            side_questions::USAGE
                        } else {
                            NEED_TASK
                        }
                    );
                    continue;
                }
                if terminal.slash_commands && recap::command(&task.text) {
                    println!(
                        "{}",
                        if state.history.0.is_empty() {
                            recap::EMPTY
                        } else {
                            NEED_TASK
                        }
                    );
                    continue;
                }
                if terminal.slash_commands && tui::compact_command(&task.text).is_some() {
                    println!("No messages to compact.");
                    continue;
                }
                return Ok(Some(PromptTurn::Task(task)));
            }
            Some(tui::Input::Resume(choice)) => {
                let peers = terminal.mcp.as_ref().and_then(|mcp| mcp.peers.as_deref());
                let result = async {
                    if let Some(path) = choose_resume_session(
                        cwd,
                        choice.as_deref(),
                        true,
                        Some((&state.journal, peers)),
                    )? {
                        if let Some(target) = background_sessions::running_conversation(&path)? {
                            return Err(attach_command(&target));
                        }
                        resume_saved_session(
                            &path,
                            resume_options,
                            context_files,
                            (cwd, directories),
                            (&terminal.background, state),
                            (
                                None,
                                model_controls
                                    .settings
                                    .permissions
                                    .active_mode()
                                    .map_or("workspace-write", ClaudePermissionMode::name),
                            ),
                        )
                        .await?;
                    }
                    Ok::<(), io::Error>(())
                }
                .await;
                if let Err(error) = result {
                    eprintln!("Cannot open session: {error}");
                }
            }
            Some(tui::Input::Clear(_)) => {
                clear_before_routing(terminal, (cwd, directories, context_files), state, false)
                    .await?;
                composer.reset_conversation();
            }
            Some(tui::Input::Rewind(_)) => println!("No prompts to rewind."),
            Some(tui::Input::Export(argument)) => {
                println!("{}", tui::export::empty_notice(&argument))
            }
            Some(_) => println!("{NEED_TASK}"),
            None => return Ok(None),
        }
    }
}

pub(crate) async fn clear_before_routing(
    terminal: &mut Terminal,
    (cwd, directories, files): (&Path, &DirectorySettings, &noa_code_tools::ContextFiles),
    state: &mut sessions::ConversationState,
    managed: bool,
) -> io::Result<()> {
    let prompt = directories
        .prepare_conversation_prompt(&files.explicit_workspace_directories())
        .map_err(io::Error::other)?;
    terminal.background.reset().await;
    directories.end_session(cwd, EndReason::Clear).await;
    directories.start_session(None, None, managed, false)?;
    terminal
        .background
        .rebind_team(|| directories.ensure_hook_session())?;
    state.switch_conversation(sessions::ConversationState::with_prompt_state(
        None,
        prompt.is_some(),
    ));
    if let Some(mcp) = &terminal.mcp {
        mcp.held_skills.clear();
    }
    terminal.clear_web_search_limit();
    terminal.reset_conversation();
    if let Some(prompt) = prompt {
        directories.promote_main_agent_prefix();
        directories.apply_conversation_prompt(prompt, false);
    }
    let source = sdk_hooks::StartSource::Clear;
    if directories.needs_session_start(source) {
        let mut input = directories.start_input(cwd);
        input["permission_mode"] = serde_json::json!(ClaudePermissionMode::Manual.name());
        let feedback = sdk_hooks::start_session(directories, cwd, input, source, None, None).await;
        apply_session_start_feedback(feedback, terminal, &mut state.journal, files);
    }
    println!("Started a new conversation.");
    Ok(())
}
