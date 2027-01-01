use super::editor::{Editor, VimKey};
use super::input_mode::prompt_size;
use super::mentions::{EditorWorkspace, complete_file_mention};
use super::prompt::{Prompt, PromptDisplay};
use super::prompt_keys::{
    Action, EditorInput, PromptMode, chat_edit_event, checklist_key, cycle_permission_key,
    edit_key, exit_empty_shell, teammate_panel_key, thinking_key,
};
use super::session_color::session_color;
use super::status::StatusLine;
use super::working::{dialog_requested, try_idle_input};
use super::{
    approval_choices, completion, editor, exit_confirmation, history_search, keybindings,
    prompt_cleanup, screen_reader, status, status_command, terminal_events as event, transcript,
    working,
};
use crate::runtime::active_interrupt;
use crate::settings::{DirectorySettings, WheelPreferences};
use crate::{background_tasks, recap};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use noa_code_anthropic::FastModeCooldown;
use noa_code_tools::ApprovalCountdown;
use std::io;
use std::time::{Duration, Instant};

mod completions;

use completions::{Completions, MatchSources};

pub(super) enum EditorTiming<'a> {
    Idle(
        Option<Instant>,
        Option<&'a recap::Automatic>,
        Option<&'a PromptDisplay>,
        &'a WheelPreferences,
        Option<&'a mut crate::prompt_suggestions::Draft>,
    ),
    Approval(
        approval_choices::PromptOptions,
        Option<(Instant, ApprovalCountdown)>,
    ),
}

pub(super) fn pauses_countdown(countdown: ApprovalCountdown, key: KeyEvent) -> bool {
    key.kind != KeyEventKind::Release
        && (countdown == ApprovalCountdown::CriticalRemoval
            || key.modifiers.is_empty() && matches!(key.code, KeyCode::Up | KeyCode::Down))
}

pub(super) fn tick_footer(
    command: Option<&status_command::Frame<'_>>,
    branch: Option<&status::BranchFooter<'_>>,
) -> bool {
    let changed = branch.is_some_and(status::BranchFooter::tick);
    command.is_some_and(|command| {
        command.tick(prompt_size(), branch.and_then(status::BranchFooter::value))
    }) || changed
}

pub(super) fn read_editor(
    editor: &mut Editor,
    mode: PromptMode,
    status: Option<&StatusLine<'_>>,
    (skill_commands, mcp, advisor_enabled): (&[String], Option<&crate::mcp::Connections>, bool),
    workspace: Option<EditorWorkspace<'_>>,
    background: Option<(&background_tasks::Tasks, &DirectorySettings)>,
    timing: Option<EditorTiming<'_>>,
) -> io::Result<Option<EditorInput>> {
    let idle_input = if mode != PromptMode::Reply && background.is_some() {
        let Some(input) = try_idle_input() else {
            return Ok(Some(EditorInput::Background));
        };
        Some(input)
    } else {
        None
    };
    if mode != PromptMode::Reply
        && let Some(workspace) = workspace
    {
        editor.bind_history_directory(workspace.cwd);
    }
    let (mut deadline, countdown, approval_options, recap, display, wheel, mut draft_suggestion) =
        match timing {
            Some(EditorTiming::Idle(at, recap, display, wheel, suggestion)) => {
                (at, None, None, recap, display, Some(wheel), suggestion)
            }
            Some(EditorTiming::Approval(options, timed)) => {
                let (at, countdown) = timed.unzip();
                (at, countdown, Some(options), None, None, None, None)
            }
            None => (None, None, None, None, None, None, None),
        };
    let open_prompt = || {
        let mut prompt = Prompt::enter_with_output(countdown.is_some())?;
        if let Some(options) = approval_options {
            prompt.enable_approval(options, countdown.is_some())?;
        }
        if mode != PromptMode::Reply && prompt._mode.restore {
            event::recover_input_typed_before_raw_mode()?;
        }
        prompt.session_color = status.and_then(|status| session_color(status.state));
        prompt.checklist = background.map(|(tasks, _)| tasks.checklist().clone());
        prompt.mods = background.map(|(_, directories)| directories.mods());
        prompt.display = display.cloned();
        if let Some(wheel) = wheel {
            prompt.wheel = wheel.clone();
        }
        Ok::<_, io::Error>(prompt)
    };
    let mut chat = keybindings::ChatInput::default();
    let approval = (mode == PromptMode::Reply)
        .then(background_tasks::active_approval)
        .flatten();
    let stop_agents = background
        .map(|(tasks, _)| tasks)
        .or_else(|| approval.as_ref().map(|approval| &approval.tasks));
    let mut shortcut_notice = chat.refresh_notice();
    let mut terminal = open_prompt()?;
    let mut inventory_update = mcp.map(|mcp| Box::pin(mcp.inventory_changed()));
    let ide = workspace.and_then(|workspace| workspace.ide.map(|ide| (ide, workspace.cwd)));
    let insert_mentions =
        |editor: &mut Editor| ide.is_some_and(|(ide, cwd)| editor.insert_ide_mentions(ide, cwd));
    insert_mentions(editor);
    let interrupt = (mode == PromptMode::Reply).then(active_interrupt).flatten();
    let sources = MatchSources {
        mode,
        skill_commands,
        mcp,
        advisor_enabled,
        background,
        workspace,
        status,
    };
    let mut completions = Completions::new(editor, &sources);
    let can_fire = status
        .is_some_and(|status| crate::scheduled_tasks::can_fire(status.state.history.1.as_ref()));
    let teammate = status.and_then(|status| status.teammate);
    let watch_channels = mode != PromptMode::Reply
        && can_fire
        && teammate.is_none()
        && mcp.is_some_and(crate::mcp::Connections::watches_channel_events);
    let status_command = status.and_then(|status| status.command.as_ref());
    let branch = status.and_then(|status| status.branch.as_ref());
    let goal_started_at = status
        .filter(|_| teammate.is_none())
        .and_then(|status| status.goal_started_at);
    let tick_status = || tick_footer(status_command, branch);
    let mut escape_at = None;
    'redraw: loop {
        if idle_input.is_some() && dialog_requested()
            || watch_channels && mcp.is_some_and(crate::mcp::Connections::channel_events_pending)
        {
            return Ok(Some(EditorInput::Background));
        }
        if let Some(summary) = recap.and_then(recap::Automatic::take) {
            return Ok(Some(EditorInput::Recap(summary)));
        }
        tick_status();
        let now = Instant::now();
        let diff_open = terminal.poll_diff().0;
        editor.exit_confirmation.expire(now);
        if chat.chord.expire(now) {
            shortcut_notice = Some(keybindings::SEQUENCE_TIMED_OUT.into());
        }
        let fast_until = status
            .and_then(|status| status.fast_cooldown)
            .and_then(FastModeCooldown::until);
        let goal_tick = goal_started_at
            .map(|started| started + Duration::from_secs(started.elapsed().as_secs() + 1));
        let wait_until = deadline
            .into_iter()
            .chain(chat.chord.deadline)
            .chain(editor.exit_confirmation.deadline())
            .chain(fast_until)
            .chain(goal_tick)
            .min();
        let command_menu = matches!(mode, PromptMode::Task | PromptMode::ContextFull)
            && completions.mid_commands.is_none()
            && !screen_reader::enabled()
            && completion::is_command_menu(editor.text(), &completions.matches);
        let ordered;
        let visible = if let Some(index) = completions.selected.filter(|_| !command_menu) {
            ordered = completions.matches[index..]
                .iter()
                .chain(&completions.matches[..index])
                .cloned()
                .collect::<Vec<_>>();
            &ordered
        } else {
            &completions.matches
        };
        let remaining = countdown.and_then(|countdown| {
            deadline.map(|deadline| {
                (
                    countdown,
                    deadline.saturating_duration_since(Instant::now()),
                )
            })
        });
        let hint = remaining.map(|(countdown, remaining)| countdown_hint(countdown, remaining));
        let hint = if approval.is_some() && shortcut_notice.is_some() {
            shortcut_notice.as_deref()
        } else {
            hint.as_deref()
        };
        let hint = hint.or_else(|| {
            if let Some(hint) = editor.exit_confirmation.hint() {
                Some(hint)
            } else if chat.chord.deadline.is_some() {
                Some(keybindings::WAITING_FOR_KEY)
            } else {
                shortcut_notice.as_deref()
            }
        });
        let activity = teammate.map(background_tasks::Job::teammate_status);
        if matches!(mode, PromptMode::Task | PromptMode::TaskWithoutCommands) {
            terminal.edit_hint = chat.edit_hint();
        }
        terminal.bottom_hint = chat.scroll_bottom_hint();
        terminal.completion_hint = chat.completion_hint();
        terminal.menu_keys = chat.menu_keys();
        let suggestions = match &completions.mid_commands {
            Some(commands) => completion::Suggestions::Commands(commands),
            None if command_menu => completion::Suggestions::Menu(
                &completions.matches,
                completions.selected.unwrap_or(0),
            ),
            None => completion::Suggestions::Entries(visible),
        };
        if let Some(suggestion) = draft_suggestion.as_deref_mut() {
            if editor.text().is_empty()
                && !editor.has_images()
                && editor.vim_typing()
                && editor.history_search.is_none()
            {
                suggestion.poll()?;
                terminal.suggested_prompt = suggestion
                    .text()
                    .filter(|_| hint.is_none() && terminal.shortcut_help.is_none())
                    .map(str::to_owned);
            } else {
                suggestion.dismiss();
                terminal.suggested_prompt = None;
            }
        }
        let layout = terminal.draw_with_hint(editor, mode, status, suggestions, hint)?;
        if let Some((background, directories)) = background {
            loop {
                if idle_input.is_some() && dialog_requested() {
                    return Ok(Some(EditorInput::Background));
                }
                let completing_mcp =
                    mcp.is_some() && (editor.text().contains(&'/') || editor.text().contains(&'@'));
                if completing_mcp
                    && let Some(mcp) = mcp
                    && let Some(update) = &mut inventory_update
                    && futures_util::FutureExt::now_or_never(update.as_mut()).is_some()
                {
                    update.as_mut().set(mcp.inventory_changed());
                    completions.refresh(editor, &sources);
                    continue 'redraw;
                }
                if insert_mentions(editor) {
                    completions.refresh(editor, &sources);
                    continue 'redraw;
                }
                if let Some(summary) = recap.and_then(recap::Automatic::take) {
                    return Ok(Some(EditorInput::Recap(summary)));
                }
                if let Some(suggestion) = draft_suggestion.as_deref_mut()
                    && suggestion.poll()?
                {
                    continue 'redraw;
                }
                noa_code_noa::TerminalTab::set_background_progress(background.has_running_agents());
                let observing_plugin_changes = background.observing_plugin_changes();
                if can_fire
                    && editor.text().is_empty()
                    && editor.history_search.is_none()
                    && editor.exit_confirmation.deadline().is_none()
                    && chat.chord.deadline.is_none()
                    && background.schedules().ready(false)
                    && !event::poll(Duration::ZERO)?
                {
                    return Ok(Some(EditorInput::Background));
                }
                if background.needs_attention()
                    || watch_channels
                        && mcp.is_some_and(crate::mcp::Connections::channel_events_pending)
                {
                    return Ok(Some(EditorInput::Background));
                }
                if teammate.is_some()
                    && status.is_some_and(|status| {
                        status.state.history.1 == Some(noa_code_core::StopReason::EndTurn)
                    })
                    && background.has_plan_review_notification()
                {
                    return Ok(Some(EditorInput::Background));
                }
                if directories.has_file_notices() {
                    return Ok(Some(EditorInput::FileNotice));
                }
                if activity != teammate.map(background_tasks::Job::teammate_status) {
                    continue 'redraw;
                }
                if tick_status() {
                    continue 'redraw;
                }
                if terminal.theme_changed() {
                    continue 'redraw;
                }
                if diff_open && terminal.poll_diff().1 {
                    continue 'redraw;
                }
                if !background.has_running_tasks()
                    && !background.receives_team_mail()
                    && !observing_plugin_changes
                    && !(can_fire
                        && (background.schedules().has_jobs()
                            || background.schedules().watching_project()))
                    && !directories.watching_files()
                    && status_command.is_none()
                    && branch.is_none()
                    && !ide.is_some_and(|(ide, _)| ide.connected_to_editor())
                    && !diff_open
                    && !completing_mcp
                    && !watch_channels
                    && terminal.theme_revision.is_none()
                    && !recap.is_some_and(recap::Automatic::waiting)
                    && !draft_suggestion
                        .as_deref()
                        .is_some_and(crate::prompt_suggestions::Draft::waiting)
                {
                    break;
                }
                let interval = Duration::from_millis(50);
                let wait = wait_until.map_or(interval, |deadline| {
                    interval.min(deadline.saturating_duration_since(std::time::Instant::now()))
                });
                if event::poll(wait)? {
                    break;
                }
                if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
                    return Ok(Some(EditorInput::DeadlineElapsed));
                }
                let now = Instant::now();
                if chat.chord.deadline.is_some_and(|deadline| now >= deadline)
                    || editor
                        .exit_confirmation
                        .deadline()
                        .is_some_and(|deadline| now >= deadline)
                    || fast_until.is_some_and(|until| now >= until)
                    || goal_tick.is_some_and(|until| now >= until)
                {
                    continue 'redraw;
                }
            }
        }
        if let Some((_, remaining)) = remaining {
            if interrupt
                .as_ref()
                .is_some_and(|interrupt| interrupt.requested())
            {
                return Ok(None);
            }
            if remaining.is_zero() {
                return Ok(Some(EditorInput::DeadlineElapsed));
            }
            if !event::poll(remaining.min(Duration::from_secs(1)))? {
                continue;
            }
        } else if let Some(interrupt) = &interrupt {
            while !event::poll(Duration::from_millis(100))? {
                if interrupt.requested() {
                    return Ok(None);
                }
            }
            if interrupt.requested() {
                return Ok(None);
            }
        }
        if mode != PromptMode::Reply
            && let Some(wait_until) = wait_until
            && !event::poll(wait_until.saturating_duration_since(Instant::now()))?
        {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(Some(EditorInput::DeadlineElapsed));
            }
            continue;
        }
        if idle_input.is_some() && dialog_requested() {
            return Ok(Some(EditorInput::Background));
        }
        let mut event = event::read()?;
        terminal.pointer_event = matches!(
            event,
            Event::Mouse(_) | Event::FocusLost | Event::FocusGained
        );
        working::record_input(&event);
        let approval_input = terminal.approval_input(&event, editor);
        if !matches!(approval_input, approval_choices::Input::Pass) {
            if interrupt.as_ref().is_some_and(|signal| signal.requested()) {
                return Ok(None);
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(Some(EditorInput::DeadlineElapsed));
            }
            if let approval_choices::Input::Answer(answer) = approval_input {
                editor.replace_text(answer.submit());
                return Ok(submit_draft(editor, mode, &mut shortcut_notice));
            }
            if let (Some(countdown), Event::Key(key)) = (countdown, &event)
                && pauses_countdown(countdown, *key)
            {
                deadline = None;
            }
            continue;
        }
        editor.track_kill_sequence(&event);
        if let Some(suggestion) = draft_suggestion.as_deref_mut()
            && let Some(text) = suggestion.input(&event, terminal.suggested_prompt.is_some())
        {
            editor.insert(&text);
            completions.dismissed.remember(editor);
            escape_at = None;
            completions.refresh(editor, &sources);
            continue;
        }
        if mode != PromptMode::Reply
            && editor.history_search.is_none()
            && terminal.shortcut_help_input(
                &event,
                editor,
                &mut chat,
                (
                    false,
                    matches!(mode, PromptMode::Task | PromptMode::ContextFull),
                ),
                &mut shortcut_notice,
            )
        {
            escape_at = None;
            continue;
        }
        if mode != PromptMode::Reply && editor.history_search.is_none() {
            let empty = editor.text().is_empty();
            match editor
                .exit_confirmation
                .input(&event, empty, Instant::now())
            {
                exit_confirmation::Decision::Exit => return Ok(None),
                exit_confirmation::Decision::Pending => {
                    chat.chord.cancel();
                    escape_at = None;
                    continue;
                }
                exit_confirmation::Decision::Pass => {}
            }
        }
        match editor.history_event(&event, &mut chat) {
            history_search::Action::Pass => {}
            history_search::Action::Submit => {
                if let Some(input) = submit_draft(editor, mode, &mut shortcut_notice) {
                    return Ok(Some(input));
                }
                completions.refresh(editor, &sources);
                continue;
            }
            history_search::Action::Update => continue,
            history_search::Action::Redraw => {
                terminal.redraw_requested = true;
                continue;
            }
            history_search::Action::Close => {
                completions.refresh(editor, &sources);
                continue;
            }
        }
        let completion_scope = if approval.is_none() {
            suggestions.scope(terminal.fullscreen())
        } else {
            None
        };
        let vim_menu = completion::VimMenu::new(editor, completion_scope);
        let completion_key = vim_menu.input(editor, &event, &mut chat);
        if let Event::Key(key) = event
            && completion_key.is_none()
            && !chat.completion_handles_escape(key, completion_scope)
        {
            match editor.vim_key(key, &layout) {
                VimKey::Pass(key) => event = Event::Key(key),
                VimKey::Search => {
                    if let Some(workspace) = workspace {
                        editor.search_history(workspace.cwd, terminal.fullscreen(), &chat);
                    }
                    chat.chord.cancel();
                    continue;
                }
                result => {
                    chat.chord.cancel();
                    escape_at = None;
                    shortcut_notice = match result {
                        VimKey::Error(message) => Some(message.to_owned()),
                        _ => None,
                    };
                    if !vim_menu.remains_visible(editor) {
                        completions.refresh(editor, &sources);
                    }
                    continue;
                }
            }
        }
        match event {
            Event::Mouse(_) | Event::FocusLost if terminal.hover(&event) => continue,
            Event::Mouse(mouse) if terminal.scroll_mouse(mouse, &mut chat, workspace)? => {
                continue;
            }
            Event::Mouse(mouse)
                if terminal.click_completion(mouse, editor, suggestions)
                    || terminal.click_draft(mouse, editor, &layout) =>
            {
                chat.chord.cancel();
                shortcut_notice = None;
                escape_at = None;
            }
            Event::Paste(text) => {
                if countdown == Some(ApprovalCountdown::CriticalRemoval) {
                    deadline = None;
                }
                chat.chord.cancel();
                shortcut_notice = None;
                escape_at = None;
                editor.insert_paste(&text);
            }
            Event::Key(mut key) if key.kind != KeyEventKind::Release => {
                let context = if approval.is_some() {
                    Some(keybindings::KeyContext::KillAgents)
                } else if mode == PromptMode::Reply {
                    completion_scope.map(|_| keybindings::KeyContext::Autocomplete)
                } else {
                    Some(terminal.key_context())
                };
                let binding = if let Some((binding, notice)) = completion_key {
                    shortcut_notice = notice;
                    binding
                } else if let Some(context) = context {
                    let (binding, notice) =
                        chat.accept_with_completion(key, context, completion_scope);
                    shortcut_notice = notice;
                    binding
                } else {
                    keybindings::ChatKey::Pass
                };
                if binding == keybindings::ChatKey::KillAgents {
                    if let Some(tasks) = stop_agents.filter(|_| key.kind == KeyEventKind::Press) {
                        let notice = tasks.confirm_stop_agents(Instant::now());
                        if approval
                            .as_ref()
                            .is_some_and(|approval| approval.interrupt.requested())
                        {
                            drop(terminal);
                            eprintln!("{notice}");
                            return Ok(None);
                        }
                        shortcut_notice = Some(notice);
                    }
                    continue;
                }
                if binding == keybindings::ChatKey::Redraw {
                    terminal.redraw_requested = true;
                    continue;
                }
                if let keybindings::ChatKey::Scroll(action) = binding
                    && terminal.scroll_binding(action)?
                {
                    continue;
                }
                if matches!(
                    binding,
                    keybindings::ChatKey::Waiting | keybindings::ChatKey::Canceled
                ) {
                    escape_at = None;
                    continue;
                }
                if let keybindings::ChatKey::Autocomplete(action) = binding {
                    escape_at = None;
                    completions.autocomplete(
                        action,
                        editor,
                        command_menu,
                        terminal.fullscreen(),
                        &sources,
                    );
                    continue;
                }
                if terminal.diff_key(key, &binding) {
                    continue;
                }
                if terminal.selection_key(key)? || terminal.scroll_output(key) {
                    chat.chord.cancel();
                    continue;
                }
                let mut explicit_submit = false;
                if mode != PromptMode::Reply {
                    match binding {
                        keybindings::ChatKey::HistorySearch => {
                            if let Some(workspace) = workspace {
                                editor.search_history(workspace.cwd, terminal.fullscreen(), &chat);
                                escape_at = None;
                            }
                            continue;
                        }
                        keybindings::ChatKey::PasteImage => {
                            if key.kind == KeyEventKind::Press {
                                shortcut_notice = editor.paste_image();
                            }
                            completions.refresh(editor, &sources);
                            continue;
                        }
                        keybindings::ChatKey::ExternalEditor => {
                            escape_at = None;
                            let draft: String = editor.text().iter().collect();
                            drop(terminal);
                            let reference =
                                workspace.and_then(|workspace| workspace.external_editor_reference);
                            let edited = editor::edit_draft_with_reference(&draft, reference);
                            terminal = open_prompt()?;
                            match edited {
                                Ok(edited) => editor.apply_external_edit(&edited),
                                Err(error) => shortcut_notice = Some(error.to_string()),
                            }
                            completions.refresh(editor, &sources);
                            continue;
                        }
                        keybindings::ChatKey::Stash => {
                            escape_at = None;
                            shortcut_notice = match editor.toggle_stash(None) {
                                Ok(notice) => notice.map(str::to_owned).or(shortcut_notice),
                                Err(error) => Some(error.to_string()),
                            };
                            completions.refresh(editor, &sources);
                            continue;
                        }
                        keybindings::ChatKey::QueueSubmit | keybindings::ChatKey::SendNow => {
                            if let Some(input) = submit_draft(editor, mode, &mut shortcut_notice) {
                                return Ok(Some(input));
                            }
                            completions.refresh(editor, &sources);
                            continue;
                        }
                        keybindings::ChatKey::Command(command) => {
                            if matches!(mode, PromptMode::Task | PromptMode::ContextFull) {
                                return Ok(Some(EditorInput::Command(command)));
                            }
                            continue;
                        }
                        binding => {
                            explicit_submit = binding == keybindings::ChatKey::Submit;
                            key = chat_edit_event(editor, key, binding);
                        }
                    }
                }
                if matches!(mode, PromptMode::Task | PromptMode::ContextFull)
                    && status.is_some()
                    && teammate.is_none()
                    && key.code == KeyCode::Left
                    && key.modifiers.is_empty()
                    && editor.text().is_empty()
                {
                    return Ok(Some(EditorInput::Agents));
                }
                if let Some((countdown, _)) = remaining
                    && pauses_countdown(countdown, key)
                {
                    deadline = None;
                    if countdown == ApprovalCountdown::AutoReview {
                        continue;
                    }
                }
                let shell = mode != PromptMode::Reply && editor.text().first() == Some(&'!');
                if shell && exit_empty_shell(editor, key) {
                    completions.matches.clear();
                    escape_at = None;
                    continue;
                }
                if mode != PromptMode::Reply
                    && editor.text().is_empty()
                    && (key.code == KeyCode::Esc
                        || key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                    && let Some((background, _)) = background
                    && background.schedules().cancel_wakeup(None)?
                {
                    drop(terminal);
                    println!("Pending wakeup cancelled");
                    return Ok(Some(EditorInput::Background));
                }
                let enter_completion =
                    !explicit_submit && key.code == KeyCode::Enter && key.modifiers.is_empty();
                if enter_completion
                    && completion::Commands::accept_selected(&mut completions.mid_commands, editor)
                {
                    escape_at = None;
                    continue;
                }
                if enter_completion && command_menu {
                    let index = completions.selected.unwrap_or(0);
                    if !completions.matches[index]
                        .chars()
                        .eq(editor.text().iter().copied())
                    {
                        editor.replace_text(&completions.matches[index]);
                        completions.selected = Some(index);
                        escape_at = None;
                        continue;
                    }
                }
                if matches!(mode, PromptMode::Task | PromptMode::ContextFull)
                    && key.code == KeyCode::Esc
                {
                    let now = std::time::Instant::now();
                    let double = escape_at
                        .replace(now)
                        .is_some_and(|last| now.duration_since(last) < Duration::from_millis(600));
                    if double {
                        escape_at = None;
                        if editor.text().is_empty() {
                            return Ok(Some(EditorInput::Rewind));
                        }
                        if editor.vim_mode().is_none() {
                            editor.remember_cleared_draft();
                        }
                    }
                    completions.refresh(editor, &sources);
                    continue;
                }
                escape_at = None;
                if mode != PromptMode::Reply
                    && let Some(input) = shortcut_input(key, || {
                        teammate.is_some()
                            || background.is_some_and(|(tasks, _)| tasks.has_teammates())
                    })
                {
                    return Ok(Some(input));
                }
                if enter_completion && completions.accepts_mention() {
                    let index = completions.selected.unwrap_or(0);
                    let choice = &completions.matches[index];
                    let accepted = if index < completions.local_count {
                        complete_file_mention(
                            editor,
                            key,
                            std::slice::from_ref(choice),
                            completions.selected.is_some(),
                        )
                    } else {
                        editor.replace_text(choice);
                        true
                    };
                    if accepted {
                        completions.refresh(editor, &sources);
                        continue;
                    }
                }
                if key.code == KeyCode::Tab
                    && key.modifiers.is_empty()
                    && (shell || completions.dismissed.unchanged(editor))
                {
                    continue;
                }
                if mode == PromptMode::Reply && key.code == KeyCode::Esc {
                    return Ok(None);
                }
                if let Some(interrupt) = &interrupt
                    && key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL)
                {
                    interrupt.request();
                    return Ok(None);
                }
                if mode != PromptMode::Reply {
                    let empty = editor.text().is_empty();
                    match editor
                        .exit_confirmation
                        .control_c(key, empty, Instant::now())
                    {
                        exit_confirmation::Decision::Exit => return Ok(None),
                        exit_confirmation::Decision::Pending => continue,
                        exit_confirmation::Decision::Pass => {}
                    }
                }
                let action = if explicit_submit {
                    Action::Submit
                } else if let Some(result) = editor.edit_readline(key) {
                    shortcut_notice = result.err().map(str::to_owned);
                    Action::Continue
                } else {
                    edit_key(editor, key, &layout)
                };
                match action {
                    Action::Continue => {}
                    Action::Submit => {
                        if let Some(input) = submit_draft(editor, mode, &mut shortcut_notice) {
                            if approval_options.is_some()
                                && let EditorInput::Draft(draft, _) = &input
                            {
                                approval_choices::record_typed_reply(&draft.text);
                            }
                            return Ok(Some(input));
                        }
                    }
                    Action::Exit => return Ok(None),
                }
            }
            _ => continue,
        }
        if !vim_menu.remains_visible(editor) {
            completions.refresh(editor, &sources);
        }
    }
}

fn submit_draft(
    editor: &mut Editor,
    mode: PromptMode,
    notice: &mut Option<String>,
) -> Option<EditorInput> {
    let cleanup = if mode == PromptMode::Reply {
        prompt_cleanup::Cleanup::Unchanged
    } else {
        editor.clean_submission(
            !editor.has_images() && matches!(mode, PromptMode::Task | PromptMode::ContextFull),
        )
    };
    if cleanup.ready() {
        Some(EditorInput::Draft(editor.take_queued(), cleanup.notice()))
    } else {
        *notice = cleanup.notice();
        None
    }
}

fn countdown_hint(countdown: ApprovalCountdown, remaining: Duration) -> String {
    let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
    let keys = match countdown {
        ApprovalCountdown::AutoReview => "Up/Down",
        ApprovalCountdown::CriticalRemoval => "Any key",
    };
    format!("Automatically blocks in {seconds}s · {keys} to keep open")
}

fn shortcut_input(key: KeyEvent, team_available: impl FnOnce() -> bool) -> Option<EditorInput> {
    if cycle_permission_key(key) {
        Some(EditorInput::CyclePermissions)
    } else if thinking_key(key) {
        Some(EditorInput::Thinking)
    } else if checklist_key(key) {
        Some(EditorInput::ToggleChecklist)
    } else if teammate_panel_key(key) && team_available() {
        Some(EditorInput::TeamPanel)
    } else if transcript::shortcut(key) {
        Some(EditorInput::Transcript)
    } else {
        None
    }
}
