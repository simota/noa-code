use std::ffi::OsString;
use std::io::{self};

use super::update_tab_title;
use crate::approval_dialog::approve_action_tui;
use crate::conversation::{Conversation, background_prompt, idle_background, transfer_background};
use crate::plugin_reload::activate_pending_plugins;
use crate::print_notices::reload_skills_notice;
use crate::prompt_turn::{ForegroundDestination, PromptTurn, channel_task, due_schedule};
use crate::runtime::Terminal;
use crate::session_status::status_metadata;
use crate::{
    auto_permission, background_tasks, config_controls, ide, import_config, mcp, model_controls,
    permission_controls, recap, scheduled_tasks, setup_wizards, statusline_setup, tui, usage_view,
};

pub(super) async fn read_composed(
    terminal: &mut Terminal,
    composer: &mut tui::Composer,
    resume_options: &[OsString],
    conversation: &mut Conversation<'_, '_>,
) -> io::Result<Option<PromptTurn>> {
    loop {
        if tui::dialog_requested() {
            tui::wait_for_dialog().await;
        }
        terminal.goal.sync(&conversation.state.journal);
        composer
            .set_goal_started_at(terminal.goal_started_at(conversation.model_controls.settings));
        update_tab_title(
            conversation.state,
            conversation.model_controls.settings,
            None,
        );
        activate_pending_plugins(conversation.plugin_reload, conversation.state, terminal).await;
        if !composer.viewing_teammate()
            && let Some(task) =
                channel_task(composer.has_queued_input(), terminal, conversation.state).await?
        {
            return Ok(Some(task));
        }
        if idle_background(terminal, conversation.state, approve_action_tui)?
            && (!composer.viewing_teammate() || terminal.background.has_plan_review_notification())
        {
            return Ok(Some(PromptTurn::Background));
        }
        if scheduled_tasks::can_fire(conversation.state.history.1.as_ref())
            && let Some(task) = due_schedule(
                conversation.background,
                conversation.context_files,
                false,
                conversation.directories.has_prompt_hooks(),
            )
        {
            return Ok(Some(PromptTurn::Task(task)));
        }
        composer.set_ultrathink(
            conversation.model_controls.settings.ultrathink_enabled()
                && conversation
                    .model_controls
                    .ultrathink_effort(conversation.provider, conversation.config)
                    .is_some(),
        );
        composer.set_recap_preference(
            conversation
                .model_controls
                .settings
                .away_summary_preference()
                .0,
        );
        composer.set_status_metadata(status_metadata(
            conversation.model_controls,
            (conversation.provider, conversation.config),
            conversation.directories,
            (
                conversation.plugin_reload.cwd,
                conversation.plugin_reload.styles.active_name(),
            ),
            conversation.background.spend().pricing(),
            conversation.api,
        ))?;
        let input = composer.read_task(
            conversation.state,
            terminal.latest_usage(),
            conversation.idle_deadline(terminal),
            &mut terminal.prompt_suggestion,
        )?;
        conversation
            .runtime
            .permissions
            .record(conversation.config, &mut conversation.state.journal)?;
        match input {
            Some(tui::Input::Agents) => {
                if let Some(id) = conversation
                    .background_for_agents(resume_options, composer, true)
                    .await
                {
                    return Ok(Some(PromptTurn::Detached(Some(
                        ForegroundDestination::Agents(id),
                    ))));
                }
            }
            Some(tui::Input::Thinking) => conversation.choose_thinking()?,
            Some(tui::Input::TeammateTranscript) => {
                if let Some(transcript) = composer.teammate_transcript() {
                    transcript
                        .open_teammate(async |question| {
                            conversation.side_question(question, true, terminal).await
                        })
                        .await?;
                }
            }
            Some(tui::Input::Task(task)) => {
                activate_pending_plugins(conversation.plugin_reload, conversation.state, terminal)
                    .await;
                if terminal.slash_commands
                    && !task.has_attachments()
                    && task.text.trim() == "/status"
                {
                    conversation.show_status(Some(composer), terminal.ide.as_ref())?;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some(argument) = statusline_setup::command(&task.text)
                {
                    conversation.setup_status_line(argument, true).await;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some(platform) = setup_wizards::command(&task.text)
                {
                    conversation.setup_cloud(platform, true).await;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && conversation.plugin_reload.local_doctor(&task.text)
                {
                    conversation
                        .show_doctor(&task.text, true, Some(composer))
                        .await?;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some(args) = import_config::command(&task.text)
                {
                    import_config::interactive(args, &conversation.config.cwd, true).await;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some(prompt) = conversation.runtime.forks.command(&task.text)
                {
                    conversation.launch_fork(prompt, terminal, approve_action_tui)?;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some((copy, prompt)) = background_prompt(&task.text)
                {
                    if transfer_background(conversation, resume_options, copy, prompt, true).await {
                        return Ok(Some(PromptTurn::Detached(None)));
                    }
                } else if terminal.slash_commands && auto_permission::setup::command(&task.text) {
                    conversation.setup_auto_mode(true).await;
                } else if terminal.slash_commands
                    && let Some(command) = permission_controls::Command::parse(&task.text)
                {
                    if let Some(task) = conversation.permission_command(command, true)? {
                        return Ok(Some(PromptTurn::Task(task)));
                    }
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some(command) = mcp::SlashCommand::parse(&task.text)
                {
                    command.run(conversation.mcp, true, true).await?;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && ide::command(&task.text)
                {
                    let report = terminal
                        .ide_report(&conversation.config.cwd, true, true)
                        .await;
                    if !report.is_empty() {
                        tui::print_report(None, &report)?;
                    }
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && let Some(report) = conversation
                        .plugin_reload
                        .slash_notice(
                            &task.text,
                            true,
                            !conversation.state.history.0.is_empty(),
                            task.typed_plugin_install(),
                        )
                        .await
                {
                    if !report.is_empty() {
                        println!("{report}");
                    }
                } else if terminal.slash_commands
                    && let Some(report) =
                        reload_skills_notice(&task.text, conversation.context_files)
                {
                    println!("{report}");
                } else if terminal.slash_commands
                    && let Some(report) = conversation.plugin_reload.styles.notice(&task.text)
                {
                    println!("{report}");
                } else if terminal.slash_commands
                    && let Some(report) = conversation
                        .plugin_reload
                        .notice(&task.text, !conversation.state.history.0.is_empty())
                        .await
                {
                    println!("{report}");
                } else if terminal.slash_commands
                    && let Some(argument) = config_controls::command(&task.text)
                {
                    conversation
                        .configure_settings(argument, Some(composer))
                        .await?;
                } else if terminal.slash_commands
                    && let Some(command) = background_tasks::Command::parse(&task.text)
                {
                    conversation.show_tasks(command, terminal).await?;
                } else if terminal.slash_commands
                    && conversation.handle_workflow_command(&task.text, true)?
                {
                } else if terminal.slash_commands
                    && let Some(command) = model_controls::Command::parse(&task.text)
                {
                    conversation.select_model(command, Some(composer)).await?;
                } else if terminal.slash_commands
                    && let Some(all) = tui::context_command(&task.text)
                {
                    conversation.show_context(
                        all,
                        composer.fullscreen().then_some(&*terminal),
                        true,
                    )?;
                } else if terminal.slash_commands
                    && let Some(command) = usage_view::command(&task.text)
                {
                    conversation
                        .show_usage(command, true, Some(composer))
                        .await?;
                } else if terminal.slash_commands
                    && let Some(question) = tui::side_question(&task.text)
                {
                    conversation.side_question(question, true, terminal).await?;
                } else if terminal.slash_commands
                    && !task.has_attachments()
                    && recap::command(&task.text)
                {
                    composer.cancel_recap();
                    conversation.show_recap().await;
                } else if terminal.slash_commands
                    && let Some(argument) = tui::copy_command(&task.text)
                {
                    conversation.copy_answer(argument, true);
                } else if terminal.slash_commands
                    && let Some(argument) = tui::color_command(&task.text)
                {
                    conversation.color(argument)?;
                } else if terminal.slash_commands
                    && let Some(path) = tui::add_dir_command(&task.text)
                {
                    tui::add_directory(
                        &conversation.config.cwd,
                        conversation.context_files,
                        conversation.directories,
                        path,
                        true,
                    )?;
                } else if terminal.slash_commands
                    && let Some(path) = tui::cd_command(&task.text)
                {
                    if let Err(error) = conversation
                        .change_directory(path, resume_options, true)
                        .await
                    {
                        eprintln!("Cannot change working directory: {error}");
                    }
                } else {
                    let mut task = task;
                    if terminal.slash_commands
                        && !task.has_attachments()
                        && let Some(prompt) = conversation.workflow_launch_prompt(&task.text)
                    {
                        task.text = prompt;
                    }
                    return Ok(Some(PromptTurn::Task(task)));
                }
            }
            Some(tui::Input::Background) => {
                if idle_background(terminal, conversation.state, approve_action_tui)?
                    && (!composer.viewing_teammate()
                        || terminal.background.has_plan_review_notification())
                {
                    return Ok(Some(PromptTurn::Background));
                }
            }
            Some(tui::Input::IdleDeadline) => {
                if conversation.run_idle_work(terminal, Some(composer)).await? {
                    return Ok(Some(PromptTurn::Background));
                }
            }
            Some(tui::Input::Resume(choice)) => {
                if let Some(destination) = conversation
                    .resume(choice.as_deref(), resume_options, Some(composer), true)
                    .await
                {
                    return Ok(Some(PromptTurn::Detached(Some(destination))));
                }
            }
            Some(tui::Input::Rename(name)) => conversation.rename(&name),
            Some(tui::Input::Peers(query)) => mcp::show_peers(Some(conversation.mcp), &query),
            Some(tui::Input::Clear(name)) => {
                if conversation.clear(&name, terminal).await {
                    tui::command_output::discard();
                    composer.reset_conversation();
                }
            }
            Some(tui::Input::Branch(name)) => conversation.branch(&name, terminal).await,
            Some(tui::Input::Rewind(argument)) => {
                conversation
                    .rewind(&argument, Some(composer), terminal)
                    .await?;
            }
            Some(tui::Input::Save(path)) => conversation.save(&path),
            Some(tui::Input::Export(argument)) => conversation.export(&argument, true),
            Some(kind @ (tui::Input::Review | tui::Input::SecurityReview)) => {
                let transcript = composer.live_transcript(conversation.state, None);
                terminal.working_status =
                    composer.prepare_working_status(conversation.state, terminal.latest_usage());
                let result = tui::while_working(
                    Some(composer),
                    Some(&transcript),
                    conversation.review(terminal, matches!(kind, tui::Input::SecurityReview)),
                )
                .await;
                terminal.working_status = None;
                result?;
            }
            Some(tui::Input::Handoff(path)) => {
                conversation.handoff(path.as_deref(), terminal).await
            }
            None => return Ok(None),
        }
    }
}
