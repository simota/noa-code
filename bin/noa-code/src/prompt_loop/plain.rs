use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::Path;

use noa_code_agent::{CONVERSATION_CLOSED, is_conversation_ended};

use super::update_tab_title;
use crate::approval_dialog::approve_action;
use crate::conversation::{
    Conversation, background_prompt, idle_background, show_tasks, transfer_background,
};
use crate::plugin_reload::activate_pending_plugins;
use crate::print_notices::reload_skills_notice;
use crate::prompt_turn::{PromptTurn, channel_task, due_schedule};
use crate::runtime::{Terminal, read_task};
use crate::{
    auto_permission, background_tasks, config_controls, goal, ide, import_config, mcp,
    model_controls, permission_controls, recap, runtime, scheduled_tasks, settings, setup_wizards,
    shell_mode, statusline_setup, tui, usage_view,
};

pub(super) async fn read_plain(
    terminal: &mut Terminal,
    resume_options: &[OsString],
    conversation: &mut Conversation<'_, '_>,
) -> io::Result<Option<PromptTurn>> {
    loop {
        if tui::dialog_requested() {
            tui::wait_for_dialog().await;
        }
        terminal.goal.sync(&conversation.state.journal);
        update_tab_title(
            conversation.state,
            conversation.model_controls.settings,
            None,
        );
        activate_pending_plugins(conversation.plugin_reload, conversation.state, terminal).await;
        if let Some(task) = channel_task(
            terminal.plain.has_queued_input(),
            terminal,
            conversation.state,
        )
        .await?
        {
            return Ok(Some(task));
        }
        if idle_background(terminal, conversation.state, approve_action)? {
            return Ok(Some(PromptTurn::Background));
        }
        let can_fire = scheduled_tasks::can_fire(conversation.state.history.1.as_ref());
        if can_fire
            && let Some(task) = due_schedule(
                conversation.background,
                conversation.context_files,
                false,
                conversation.directories.has_prompt_hooks(),
            )
        {
            return Ok(Some(PromptTurn::Task(task)));
        }
        terminal.plain.prepare_history(
            conversation.state,
            &conversation.config.cwd,
            conversation.model_controls.settings,
        );
        let task = match read_task(
            terminal,
            conversation.directories,
            conversation.context_files,
            conversation.idle_deadline(terminal),
            can_fire,
        )? {
            Some(runtime::PlainInput::Task(task)) => {
                activate_pending_plugins(conversation.plugin_reload, conversation.state, terminal)
                    .await;
                task
            }
            Some(runtime::PlainInput::FileNotice) => {
                tui::show_file_notices(conversation.directories);
                continue;
            }
            Some(runtime::PlainInput::IdleDeadline) => {
                if conversation.run_idle_work(terminal, None).await? {
                    return Ok(Some(PromptTurn::Background));
                }
                continue;
            }
            Some(runtime::PlainInput::Background) => {
                if idle_background(terminal, conversation.state, approve_action)? {
                    return Ok(Some(PromptTurn::Background));
                }
                continue;
            }
            None => return Ok(None),
        };
        if task.has_images() {
            if conversation
                .state
                .history
                .1
                .as_ref()
                .is_some_and(is_conversation_ended)
            {
                println!("{CONVERSATION_CLOSED}");
                continue;
            }
            return Ok(Some(PromptTurn::Task(tui::Task::from_terminal_draft(task))));
        }
        let typed_git_install = task.typed_plugin_install_prefix();
        let task = task.text;
        if terminal.slash_commands && tui::keybindings::command(&task) {
            tui::keybindings::open_config();
            continue;
        }
        if terminal.slash_commands && tui::terminal_setup::command(&task) {
            tui::terminal_setup::run();
            continue;
        }
        if terminal.slash_commands && task.trim() == "/status" {
            conversation.show_status(None, terminal.ide.as_ref())?;
            continue;
        }
        if terminal.slash_commands
            && let Some(argument) = statusline_setup::command(&task)
        {
            conversation.setup_status_line(argument, false).await;
            continue;
        }
        if terminal.slash_commands
            && let Some(platform) = setup_wizards::command(&task)
        {
            conversation.setup_cloud(platform, false).await;
            continue;
        }
        if terminal.slash_commands && conversation.plugin_reload.local_doctor(&task) {
            conversation.show_doctor(&task, false, None).await?;
            continue;
        }
        if terminal.slash_commands
            && let Some(args) = import_config::command(&task)
        {
            import_config::interactive(args, &conversation.config.cwd, false).await;
            continue;
        }
        if terminal.slash_commands && task.trim() == "/skills" {
            println!(
                "{}",
                tui::skills_report(conversation.context_files, conversation.mcp, None)
            );
            continue;
        }
        if terminal.slash_commands && tui::memory::command(&task) {
            tui::memory::run(
                conversation.directories,
                &conversation.context_files.explicit_workspace_directories(),
                false,
            );
            continue;
        }
        let closed = conversation
            .state
            .history
            .1
            .as_ref()
            .is_some_and(is_conversation_ended);
        if (terminal.slash_commands || closed)
            && let ("/help", topic) = tui::split_command(&task)
        {
            println!(
                "{}",
                tui::command_help(
                    topic,
                    !conversation.model_controls.settings.advisor_disabled()
                )
            );
            continue;
        }
        if terminal.slash_commands && task.trim() == "/focus" {
            println!("/focus requires an interactive fullscreen terminal.");
            continue;
        }
        if terminal.slash_commands
            && let ("/tui", argument) = tui::split_command(&task)
        {
            println!("{}", settings::TerminalRenderer::classic_command(argument));
            continue;
        }
        if terminal.slash_commands && tui::split_command(&task).0 == "/scroll-speed" {
            println!("{}", tui::transcript::SCROLL_SPEED_REQUIRES_FULLSCREEN);
            continue;
        }
        if closed {
            let (command, args) = task.split_once(' ').unwrap_or((&task, ""));
            match command {
                "/exit" | "/quit" if args.is_empty() => return Ok(None),
                _ if tui::leaves_closed_conversation(command) => {}
                _ => {
                    println!("{CONVERSATION_CLOSED}");
                    continue;
                }
            }
        }
        if !terminal.slash_commands && !closed || shell_mode::command(&task).is_some() {
            return Ok(Some(PromptTurn::Task(tui::Task::from_terminal(task))));
        }
        if let Some(prompt) = conversation.runtime.forks.command(&task) {
            conversation.launch_fork(prompt, terminal, approve_action)?;
            continue;
        }
        if let Some((copy, prompt)) = background_prompt(&task) {
            if transfer_background(conversation, resume_options, copy, prompt, false).await {
                return Ok(Some(PromptTurn::Detached(None)));
            }
            continue;
        }
        if let Some(notice) = tui::agents_notice(&task) {
            println!("{notice}");
            continue;
        }
        if tui::hook_browser::command(&task) {
            tui::hook_browser::open(conversation.directories, false)?;
            continue;
        }
        if let Some(command) = background_tasks::Command::parse(&task) {
            show_tasks(conversation.background, command);
            continue;
        }
        if conversation.handle_workflow_command(&task, false)? {
            continue;
        }
        if let Some(command) = permission_controls::Command::parse(&task) {
            if let Some(task) = conversation.permission_command(command, false)? {
                return Ok(Some(PromptTurn::Task(task)));
            }
            continue;
        }
        if auto_permission::setup::command(&task) {
            conversation.setup_auto_mode(false).await;
            continue;
        }
        if let Some(command) = model_controls::Command::parse(&task) {
            conversation.select_model(command, None).await?;
            continue;
        }
        if let Some(argument) = config_controls::command(&task) {
            conversation.configure_settings(argument, None).await?;
            continue;
        }
        if let Some(command) = mcp::SlashCommand::parse(&task) {
            command
                .run(conversation.mcp, false, io::stdin().is_terminal())
                .await?;
            continue;
        }
        if ide::command(&task) {
            let report = terminal
                .ide_report(&conversation.config.cwd, false, io::stdin().is_terminal())
                .await;
            if !report.is_empty() {
                println!("{report}");
            }
            continue;
        }
        if let Some(report) = conversation
            .plugin_reload
            .slash_notice(
                &task,
                false,
                !conversation.state.history.0.is_empty(),
                typed_git_install,
            )
            .await
        {
            if !report.is_empty() {
                println!("{report}");
            }
            continue;
        }
        if let Some(report) = reload_skills_notice(&task, conversation.context_files) {
            println!("{report}");
            continue;
        }
        if let Some(report) = conversation.plugin_reload.styles.notice(&task) {
            println!("{report}");
            continue;
        }
        if let Some(report) = conversation
            .plugin_reload
            .notice(&task, !conversation.state.history.0.is_empty())
            .await
        {
            println!("{report}");
            continue;
        }
        if let Some(name) = tui::clear_command(&task) {
            conversation.clear(name, terminal).await;
            continue;
        }
        if let Some(name) = tui::branch_command(&task) {
            conversation.branch(name, terminal).await;
            continue;
        }
        if let Some((_, argument)) = tui::rewind_command(&task) {
            conversation.rewind(argument, None, terminal).await?;
            continue;
        }
        if let Some(all) = tui::context_command(&task) {
            conversation.show_context(all, None, false)?;
            continue;
        }
        if let Some(command) = usage_view::command(&task) {
            conversation.show_usage(command, false, None).await?;
            continue;
        }
        if recap::command(&task) {
            conversation.show_recap().await;
            continue;
        }
        if goal::command(&task).is_some() {
            return Ok(Some(PromptTurn::Task(tui::Task::new(task))));
        }
        if let Some(question) = tui::side_question(&task) {
            conversation
                .side_question(question, false, terminal)
                .await?;
            continue;
        }
        if let Some(argument) = tui::copy_command(&task) {
            conversation.copy_answer(argument, false);
            continue;
        }
        if let Some(argument) = tui::color_command(&task) {
            conversation.color(argument)?;
            continue;
        }
        let cwd = &conversation.config.cwd;
        if let Some(path) = tui::add_dir_command(&task) {
            tui::add_directory(
                cwd,
                conversation.context_files,
                conversation.directories,
                path,
                false,
            )?;
            continue;
        }
        if let Some(path) = tui::cd_command(&task) {
            if let Err(error) = conversation
                .change_directory(path, resume_options, false)
                .await
            {
                eprintln!("Cannot change working directory: {error}");
            }
            continue;
        }
        match task.split_once(' ').unwrap_or((&task, "")) {
            (command @ "/save", path) if path.trim().is_empty() => {
                println!("Use {command} <path>");
            }
            ("/save", path) => {
                conversation.save(&cwd.join(path.trim()));
            }
            ("/export", path) => {
                conversation.export(path.trim(), false);
            }
            ("/diff", "") => tui::show_diff(cwd),
            (command @ ("/review" | "/security-review"), "") => {
                conversation
                    .review(terminal, command == "/security-review")
                    .await
            }
            ("/rename", name) => conversation.rename(name.trim()),
            ("/list-agents" | "/peers", query) => mcp::show_peers(Some(conversation.mcp), query),
            ("/resume" | "/continue", choice) => {
                let choice = (!choice.trim().is_empty()).then(|| Path::new(choice.trim()));
                if let Some(destination) = conversation
                    .resume(choice, resume_options, None, false)
                    .await
                {
                    return Ok(Some(PromptTurn::Detached(Some(destination))));
                }
            }
            ("/handoff", path) => {
                let path = path.trim();
                conversation
                    .handoff(
                        (!path.is_empty()).then(|| cwd.join(path)).as_deref(),
                        terminal,
                    )
                    .await;
            }
            _ => {
                let task = conversation.workflow_launch_prompt(&task).unwrap_or(task);
                let mut task = tui::Task::from_terminal(task);
                if conversation.directories.has_prompt_hooks() {
                    return Ok(Some(PromptTurn::Task(task)));
                }
                match task.apply_project_skill(conversation.context_files) {
                    Ok(()) => return Ok(Some(PromptTurn::Task(task))),
                    Err(error) => eprintln!("Cannot load skill: {error}"),
                }
            }
        }
    }
}
