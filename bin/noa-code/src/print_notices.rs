use std::io::{self, IsTerminal, Write};

use noa_code_agent::Agent;
use noa_code_core::StopReason;

use crate::compaction_report::COMPACTION_UNAVAILABLE;
use crate::{
    auto_permission, model_controls, permission_controls, plugins, print_output, recap, sessions,
    settings, setup_wizards, side_questions, statusline_setup, tui, usage_view, workspace_move,
};

#[derive(Clone, Copy)]
pub(crate) enum LocalPrintNotice {
    Unavailable(&'static str),
    Guidance(&'static str),
}

impl LocalPrintNotice {
    pub(crate) fn report(self) -> &'static str {
        match self {
            Self::Unavailable(report) | Self::Guidance(report) => report,
        }
    }

    pub(crate) fn write(self, output: Option<&mut print_output::Output>) -> io::Result<()> {
        match (self, output) {
            (Self::Unavailable(report), Some(output)) => output.unavailable_headless(report),
            (notice, output) => write_local_notice(output, notice.report()),
        }
    }
}

pub(crate) fn local_print_notice(
    text: &str,
    compaction_disabled: bool,
) -> Option<LocalPrintNotice> {
    if let Some(notice) = tui::agents_notice(text) {
        return Some(LocalPrintNotice::Guidance(notice));
    }
    let report = if compaction_disabled && tui::compact_command(text).is_some() {
        COMPACTION_UNAVAILABLE
    } else if tui::split_command(text).0 == "/status" {
        "/status isn't available in this environment."
    } else if statusline_setup::command(text).is_some() {
        statusline_setup::HEADLESS
    } else if let Some(platform) = setup_wizards::command(text) {
        setup_wizards::headless(platform)
    } else if tui::split_command(text).0 == "/subtask" {
        "/subtask isn't available in this environment."
    } else if tui::hook_browser::command(text) {
        tui::hook_browser::HEADLESS
    } else if tui::memory::command(text) {
        tui::memory::HEADLESS
    } else if auto_permission::setup::command(text) {
        auto_permission::setup::HEADLESS
    } else if tui::keybindings::command(text) {
        tui::keybindings::HEADLESS
    } else if tui::terminal_setup::command(text) {
        tui::terminal_setup::HEADLESS
    } else if let Some(notice) = permission_controls::headless_notice(text) {
        notice
    } else if tui::add_dir_command(text).is_some() {
        tui::ADD_DIR_HEADLESS
    } else if tui::cd_command(text).is_some() {
        workspace_move::HEADLESS
    } else if tui::branch_command(text).is_some() {
        "/branch isn't available in this environment."
    } else if let Some((command, _)) = tui::rewind_command(text) {
        match command {
            "/undo" => "/undo isn't available in this environment.",
            "/checkpoint" => "/checkpoint isn't available in this environment.",
            _ => "/rewind isn't available in this environment.",
        }
    } else if tui::copy_command(text).is_some() {
        tui::copy::HEADLESS
    } else if tui::export::command(text).is_some() {
        "Use noa-code export to export a saved conversation in print mode."
    } else if plugins::slash_command(text).is_some() {
        "/plugin isn't available in this environment."
    } else {
        tui::side_question(text)?;
        side_questions::HEADLESS
    };
    Some(LocalPrintNotice::Unavailable(report))
}

pub(crate) fn write_print_report(
    structured: Option<&mut print_output::Output>,
    stop: &StopReason,
    report: &str,
) -> io::Result<()> {
    if let Some(output) = structured {
        return output.finish(stop, report);
    }
    if *stop == StopReason::EndTurn {
        write_print_text(report)?;
    }
    Ok(())
}

pub(crate) fn write_print_text(report: &str) -> io::Result<()> {
    let stdout = io::stdout();
    if stdout.is_terminal() {
        writeln!(stdout.lock(), "{}", tui::safe_text(report))
    } else {
        writeln!(stdout.lock(), "{report}")
    }
}

pub(crate) fn write_model_notice(
    structured: Option<&mut print_output::Output>,
    command: model_controls::Command<'_>,
    report: &str,
) -> io::Result<()> {
    if let Some(output) = structured {
        output.command_result(report, command.name())
    } else {
        write_print_report(None, &StopReason::EndTurn, report)
    }
}

pub(crate) fn write_mcp_notice(
    structured: Option<&mut print_output::Output>,
    report: &str,
) -> io::Result<()> {
    if let Some(output) = structured {
        output.command_result(report, "mcp")
    } else {
        write_print_report(None, &StopReason::EndTurn, report)
    }
}

pub(crate) fn write_color_notice(
    structured: Option<&mut print_output::Output>,
    report: &str,
) -> io::Result<()> {
    if let Some(output) = structured {
        output.command_result(report, "color")
    } else {
        write_print_report(None, &StopReason::EndTurn, report)
    }
}

pub(crate) fn write_usage_notice(
    output: Option<&mut print_output::Output>,
    pricing: &usage_view::Pricing,
    provider: &str,
    (usage, cache): (
        &[noa_code_agent::RecordedUsage],
        Option<&noa_code_agent::PromptCacheHistory>,
    ),
    command: &str,
    cache_ttl: noa_code_anthropic::CacheTtl,
    account: usage_view::AccountUsage,
) -> io::Result<()> {
    let report = match cache.filter(|_| command == "usage") {
        Some(cache) => pricing.session_report(provider, usage, cache, cache_ttl),
        None => pricing.report(provider, usage),
    };
    let report = usage_view::prepend_account_usage(report, &account.report(false));
    if let Some(output) = output {
        output.command_result(&report, command)
    } else {
        write_print_report(None, &StopReason::EndTurn, &report)
    }
}

pub(crate) fn reload_skills_notice(
    text: &str,
    files: &noa_code_tools::ContextFiles,
) -> Option<String> {
    let arguments = tui::reload_skills_command(text)?;
    Some(if arguments.is_empty() {
        files.reload_skills_report()
    } else {
        "Usage: /reload-skills".into()
    })
}

pub(crate) fn write_local_notice(
    structured: Option<&mut print_output::Output>,
    report: &str,
) -> io::Result<()> {
    if let Some(output) = structured {
        output.finish_local(report, None)
    } else {
        write_print_report(None, &StopReason::EndTurn, report)
    }
}

pub(crate) async fn session_recap(agent: &Agent, state: &sessions::ConversationState) -> String {
    match recap::Input::from_history(&state.history.0, state.journal.compaction()) {
        Some(request) => request.report(agent.client.as_ref()).await,
        None => recap::EMPTY.to_owned(),
    }
}

pub(crate) fn write_recap_notice(
    structured: Option<&mut print_output::Output>,
    report: &str,
) -> io::Result<()> {
    match structured {
        Some(output) => output.finish_local(report, Some("recap")),
        None => write_print_report(None, &StopReason::EndTurn, report),
    }
}

pub(crate) fn write_config_notice(
    structured: Option<&mut print_output::Output>,
    report: &str,
    settings: &settings::Settings,
) -> io::Result<()> {
    match structured {
        Some(output) => {
            output.update_background_time_format(settings.time_format_preference().0);
            output.finish_local(report, Some("config"))
        }
        None => write_print_report(None, &StopReason::EndTurn, report),
    }
}

pub(crate) fn show_company_announcement(
    settings: &settings::Settings,
    composer: Option<&mut tui::Composer>,
) {
    if let Some(announcement) = settings.startup_company_announcement() {
        if let Some(composer) = composer {
            composer.show_startup_notice(announcement);
        } else {
            println!("{announcement}");
        }
    }
}
