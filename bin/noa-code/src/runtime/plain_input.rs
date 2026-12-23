use super::*;

pub enum PlainInput {
    Task(tui::QueuedDraft),
    Background,
    IdleDeadline,
    FileNotice,
}

impl PlainInput {
    fn submitted(draft: tui::QueuedDraft, slash_commands: bool) -> Option<Self> {
        if draft.has_images() {
            return Some(Self::Task(draft));
        }
        let text = draft.text.trim();
        if slash_commands && crate::plugins::slash_command(text).is_some() {
            return Some(Self::Task(draft));
        }
        (!slash_commands || text != "/exit")
            .then(|| Self::Task(tui::QueuedDraft::plain(text.to_owned())))
    }
}

pub fn read_task(
    terminal: &mut Terminal,
    directories: &crate::settings::DirectorySettings,
    skills: &noa_code_tools::ContextFiles,
    idle_deadline: Option<Instant>,
    can_fire: bool,
) -> std::io::Result<Option<PlainInput>> {
    let watch_channels = can_fire
        && terminal
            .mcp
            .as_ref()
            .is_some_and(crate::mcp::Connections::watches_channel_events);
    let _idle_input = if terminal.live_background {
        let Some(input) = tui::try_idle_input() else {
            return Ok(Some(PlainInput::Background));
        };
        Some(input)
    } else {
        None
    };
    terminal.reporter.report(AgentState::Idle);
    if let Some(draft) = terminal.plain.pop_queued() {
        terminal.prompt_suggestion.dismiss();
        return Ok(PlainInput::submitted(draft, terminal.slash_commands));
    }
    let stdin = std::io::stdin();
    if terminal.idle_prompt.is_some()
        || !terminal.plain.is_empty()
        || tui::plain::Composer::available()
        || (stdin.is_terminal()
            && (tui::screen_reader::enabled()
                || tui::terminal_events::probe_requested()
                || (std::io::stderr().is_terminal()
                    && (terminal.plain.refresh_bindings()
                        || tui::terminal_setup::uses_alt_enter()
                        || tui::terminal_events::known_keyboard_protocol()))))
    {
        return read_composer_task(
            terminal,
            directories,
            skills,
            idle_deadline,
            can_fire,
            watch_channels,
        );
    }
    read_stdin_task(
        terminal,
        directories,
        skills,
        idle_deadline,
        can_fire,
        watch_channels,
    )
}

fn channel_pending(mcp: Option<&crate::mcp::Connections>, watch_channels: bool) -> bool {
    watch_channels && mcp.is_some_and(crate::mcp::Connections::channel_events_pending)
}

fn read_composer_task(
    terminal: &mut Terminal,
    directories: &crate::settings::DirectorySettings,
    skills: &noa_code_tools::ContextFiles,
    idle_deadline: Option<Instant>,
    can_fire: bool,
    watch_channels: bool,
) -> std::io::Result<Option<PlainInput>> {
    Ok(
        match terminal.plain.read_task(
            idle_deadline,
            terminal.slash_commands,
            terminal.ide.as_ref(),
            &mut terminal.prompt_suggestion,
            |command| {
                terminal.slash_commands
                    && tui::chat_command_available(command, skills, terminal.mcp.as_ref())
            },
            |empty| {
                noa_code_noa::TerminalTab::set_background_progress(
                    terminal.background.has_running_agents(),
                );
                if terminal.live_background && tui::dialog_requested() {
                    Some(PlainInput::Background)
                } else if directories.has_file_notices() {
                    Some(PlainInput::FileNotice)
                } else if channel_pending(terminal.mcp.as_ref(), watch_channels)
                    || terminal.live_background && terminal.background.needs_attention()
                    || empty && can_fire && terminal.background.schedules().ready(false)
                {
                    Some(PlainInput::Background)
                } else if empty && idle_deadline.is_some_and(|at| Instant::now() >= at) {
                    Some(PlainInput::IdleDeadline)
                } else {
                    None
                }
            },
        )? {
            ControlFlow::Break(work) => Some(work),
            ControlFlow::Continue(task) => {
                task.and_then(|task| PlainInput::submitted(task, terminal.slash_commands))
            }
        },
    )
}

fn read_stdin_task(
    terminal: &mut Terminal,
    directories: &crate::settings::DirectorySettings,
    skills: &noa_code_tools::ContextFiles,
    idle_deadline: Option<Instant>,
    can_fire: bool,
    watch_channels: bool,
) -> std::io::Result<Option<PlainInput>> {
    let stdin = std::io::stdin();
    loop {
        if directories.has_file_notices() {
            return Ok(Some(PlainInput::FileNotice));
        }
        if channel_pending(terminal.mcp.as_ref(), watch_channels)
            || can_fire && terminal.background.schedules().ready(false)
        {
            return Ok(Some(PlainInput::Background));
        }
        if terminal.live_background
            && (tui::dialog_requested() || terminal.background.needs_attention())
        {
            return Ok(Some(PlainInput::Background));
        }
        if stdin.is_terminal() {
            eprint!("noa-code> ");
            std::io::stderr().flush()?;
        }
        while terminal.live_background
            && (terminal.background.has_running_tasks()
                || terminal.background.has_rewake_work()
                || terminal.background.receives_team_mail()
                || terminal.background.observing_plugin_changes())
            || watch_channels
            || directories.watching_files()
            || can_fire
                && (terminal.background.schedules().has_jobs()
                    || stdin.is_terminal() && terminal.background.schedules().watching_project())
        {
            noa_code_noa::TerminalTab::set_background_progress(
                terminal.background.has_running_agents(),
            );
            if directories.has_file_notices() {
                return Ok(Some(PlainInput::FileNotice));
            }
            if terminal.live_background && tui::dialog_requested()
                || terminal.background.needs_attention()
                || channel_pending(terminal.mcp.as_ref(), watch_channels)
                || can_fire && terminal.background.schedules().ready(false)
            {
                return Ok(Some(PlainInput::Background));
            }
            let interval = Duration::from_millis(75);
            let wait = idle_deadline.map_or(interval, |deadline| {
                interval.min(deadline.saturating_duration_since(Instant::now()))
            });
            if input_ready(&stdin, wait)? {
                break;
            }
            if idle_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Ok(Some(PlainInput::IdleDeadline));
            }
        }
        noa_code_noa::TerminalTab::set_background_progress(
            terminal.background.has_running_agents(),
        );
        if terminal.live_background
            && (tui::dialog_requested() || terminal.background.needs_attention())
        {
            return Ok(Some(PlainInput::Background));
        }
        if let Some(deadline) = idle_deadline {
            while !input_ready(&stdin, deadline.saturating_duration_since(Instant::now()))? {
                if Instant::now() >= deadline {
                    return Ok(Some(PlainInput::IdleDeadline));
                }
            }
        }
        let mut line = String::new();
        let bytes = stdin.read_line(&mut line)?;
        if stdin.is_terminal()
            && let Some(continued) = line.strip_suffix("\\\n")
        {
            terminal.plain.append(continued);
            terminal.plain.append("\n");
            continue;
        }
        let mut task = terminal.plain.take_text();
        task.push_str(&line);
        if stdin.is_terminal() {
            let cleanup = tui::prompt_cleanup::clean(&mut task, terminal.slash_commands);
            if let Some(notice) = cleanup.notice() {
                eprintln!("{notice}");
            }
            if matches!(cleanup, tui::prompt_cleanup::Cleanup::Review(_)) {
                task.truncate(task.trim_end_matches(['\r', '\n']).len());
                terminal.plain.append(&task);
                return read_task(terminal, directories, skills, idle_deadline, can_fire);
            }
        }
        let task = task.trim();
        if bytes == 0 || terminal.slash_commands && task == "/exit" {
            return Ok(None);
        }
        if !task.is_empty() {
            return Ok(Some(PlainInput::Task(tui::QueuedDraft::plain(
                task.to_owned(),
            ))));
        }
    }
}

pub(crate) fn input_ready(input: &impl AsRawFd, timeout: Duration) -> std::io::Result<bool> {
    use std::ffi::{c_int, c_short};
    #[cfg(any(target_os = "linux", target_os = "hurd"))]
    type DescriptorCount = std::ffi::c_ulong;
    #[cfg(not(any(target_os = "linux", target_os = "hurd")))]
    type DescriptorCount = std::ffi::c_uint;
    #[repr(C)]
    struct Descriptor {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }
    unsafe extern "C" {
        fn poll(descriptors: *mut Descriptor, count: DescriptorCount, timeout: c_int) -> c_int;
    }
    const POLLIN: c_short = 1;
    let mut fd = Descriptor {
        fd: input.as_raw_fd(),
        events: POLLIN,
        revents: 0,
    };
    let ms = timeout.as_millis().min(c_int::MAX as u128) as c_int;
    let result = unsafe { poll(&mut fd, 1, ms) };
    if result < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    Ok(result > 0)
}
