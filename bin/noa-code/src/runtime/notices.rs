use super::*;
use unicode_width::UnicodeWidthStr;

fn completion_message(elapsed: &str, timing: Option<&str>, width: usize) -> String {
    let Some(timing) = timing else {
        return format!("Turn completed{elapsed}");
    };
    let full = format!("Turn completed · {timing}");
    if full.width() + 3 <= width {
        return full;
    }
    let compact = timing.replacen(" elapsed · done ", " · ", 1);
    format!("Turn completed · {compact}")
}

#[test]
fn compact_completion_keeps_duration_and_clock_on_one_line() {
    let timing = Some("15s elapsed · done 15:45");
    assert_eq!(
        completion_message("", timing, 40),
        "Turn completed · 15s · 15:45"
    );
    assert_eq!(
        completion_message("", timing, 80),
        "Turn completed · 15s elapsed · done 15:45"
    );
    assert_eq!(
        completion_message(" in 2s", None, 40),
        "Turn completed in 2s"
    );
}

pub(crate) fn tool_rows(
    mark: &str,
    color: Color,
    name: &str,
    target: &str,
    outcome: &str,
    width: usize,
) -> Vec<String> {
    use tui::render::{Style, cells, styled};
    let enabled = tui::render::color_enabled();
    let clean = |s: &str| tui::safe_text(s).replace(['\n', '\t'], " ");
    let name = clean(name);
    let target = clean(target);
    let outcome = clean(outcome);
    let label = if name.is_empty() {
        format!("  └ {mark}")
    } else {
        format!("{mark} {name}")
    };
    let label = tui::clip_with_ellipsis(&label, width);
    let mut row = cells(
        &label,
        Style {
            bold: true,
            ..Style::color(color)
        },
    );
    let room = width.saturating_sub(label.width() + 2);
    let separate =
        !outcome.is_empty() && outcome.width() + if target.is_empty() { 0 } else { 11 } > room;
    if !target.is_empty() && room > 0 {
        let available = if separate || outcome.is_empty() {
            room
        } else {
            room - outcome.width() - 3
        };
        let target = if matches!(name.as_str(), "read" | "write" | "edit")
            && target.width() > available
            && target.contains('/')
            && available >= 8
        {
            let tail = target.rsplit('/').next().unwrap_or_default();
            let tail = tui::clip_with_ellipsis(tail, available - 3);
            let head = tui::clip_with_ellipsis(&target, available - tail.width() - 1);
            format!("{head}/{tail}")
        } else {
            tui::clip_with_ellipsis(&target, available)
        };
        row.extend(cells(&format!("  {target}"), Style::PLAIN));
    }
    if separate {
        let mut rows = vec![styled(&row, enabled)];
        rows.extend(
            tui::render::labelled("  └", color, &outcome, width)
                .iter()
                .map(|row| styled(row, enabled)),
        );
        return rows;
    }
    if !outcome.is_empty() {
        let gap = if target.is_empty() { "  " } else { " · " };
        row.extend(cells(gap, Style::PLAIN));
        row.extend(cells(
            &outcome,
            Style {
                dim: !target.is_empty(),
                ..Style::PLAIN
            },
        ));
    }
    vec![styled(&row, enabled)]
}

#[test]
fn narrow_tool_lines_keep_the_filename_and_result() {
    let rows = tool_rows(
        "✓",
        Color::Green,
        "read",
        "src/長いパス/another/module/main.rs",
        "24 lines",
        40,
    );
    assert_eq!(rows.len(), 1);
    assert!(rows[0].contains("…/main.rs"));
    assert!(rows[0].contains("24 lines"));
    let rows = tool_rows(
        "✓",
        Color::Green,
        "grep",
        "query",
        "14 matches in 6 files",
        26,
    );
    assert!(rows[0].contains("query"));
    assert!(rows[1].contains("14 matches in 6 files"));
}

impl Terminal {
    pub(super) fn switch_model(&mut self, from: &str, to: &str, detail: &str) {
        self.clear_advisor_activity();
        if let Some(turn) = &mut self.display_turn {
            turn.message = None;
        }
        self.model_cache.record(to);
        self.file_read_state
            .set_implicit_reads(crate::sdk_file::allows_implicit_read(to));
        if let Some(transcript) = &self.transcript {
            transcript.reset_partial();
        }
        if let Some(output) = &mut self.structured_output {
            output.model_fallback(from, to);
        }
        self.reporter.report(AgentState::Working(detail));
        if tui::screen_reader::enabled() {
            self.end_response();
            tui::screen_reader::prepark();
            eprintln!("warning: {}", tui::safe_text(detail));
        } else if self.rich {
            self.announce("Model fallback", detail, tui::transcript::Tone::Warning);
        } else {
            if !self.final_only {
                println!();
            }
            eprintln!("{}", tui::safe_text(detail));
        }
    }

    pub fn finish_turn(
        &mut self,
        stop: &StopReason,
        success: bool,
        report: &str,
        timing: Option<&str>,
    ) {
        tui::end_activity();
        self.pending_calls.clear();
        let failure_shown = std::mem::take(&mut self.failure_shown);
        let elapsed = self
            .turn_started
            .take()
            .map(|started| format!(" in {}", format_elapsed(started.elapsed())))
            .unwrap_or_default();
        let completed = success && *stop == StopReason::EndTurn;
        if let Some(links) = &self.footer_links {
            links.finish(completed);
        }
        self.clear_advisor_activity();
        let timing = timing.filter(|_| completed);
        if tui::screen_reader::enabled() {
            self.end_response();
            if let Some(timing) = timing {
                tui::screen_reader::prepark();
                println!("{timing}");
            }
            if completed {
                eprint!("\x07");
            }
        } else if self.rich {
            self.end_response();
            if success {
                self.print_fullscreen_turn();
                let width = tui::render::columns();
                let message = completion_message(&elapsed, timing, width);
                print!("\r\n");
                if let Some(transcript) = &self.transcript {
                    transcript.turn_completed(timing);
                }
                self.notice("✓", &message, Color::Green);
            } else {
                let (heading, detail) =
                    stop_notice(stop, report, &elapsed, self.slash_commands, failure_shown);
                self.announce_outcome(heading, &detail, tui::transcript::Tone::Failure);
            }
        } else if let Some(timing) = timing {
            self.end_response();
            println!("{timing}");
        }
    }

    pub(super) fn end_response(&mut self) {
        if self.response_open && tui::screen_reader::enabled() {
            println!();
        }
        self.response_line.finish();
        self.response_open = false;
    }

    pub(super) fn clear_advisor_activity(&mut self) {
        self.advisor_call = None;
        if let Some(transcript) = &self.transcript {
            transcript.advisor_activity(None);
        }
    }

    pub fn show_findings(&mut self, text: &str) {
        if self.rich {
            self.announce("Review findings", text, tui::transcript::Tone::Info);
        } else {
            println!("Review findings\n{text}");
        }
    }

    pub(super) fn ask_refusal_switch(&mut self, to: &str) -> bool {
        self.end_response();
        let switch = format!("Switch to {to}");
        let options = [(switch.as_str(), false), ("Edit prompt", false)];
        let title = "A safety classifier flagged this request";
        let rich = self.rich;
        let choose = || {
            tui::select_menu_item(title, &options, !rich)
                .ok()
                .flatten()
                .is_some_and(|(index, _)| index == 0)
        };
        if rich {
            tui::with_dialog(choose)
        } else {
            let _pause = tui::plain::pause();
            choose()
        }
    }

    pub(super) fn announce(&mut self, heading: &str, text: &str, tone: tui::transcript::Tone) {
        if let Some(transcript) = &self.transcript {
            transcript.notice(heading, text, tone);
        }
        self.notice(heading, text, tone.color());
    }

    fn announce_outcome(&mut self, heading: &str, text: &str, tone: tui::transcript::Tone) {
        if let Some(transcript) = &self.transcript {
            transcript.turn_completed(None);
            transcript.keep_unfinished_reply();
        }
        self.print_fullscreen_turn();
        if let Some(transcript) = &self.transcript {
            transcript.closing_notice(heading, text, tone);
        }
        self.notice(heading, text, tone.color());
    }

    pub(super) fn fullscreen(&self) -> bool {
        self.rich
            && self
                .transcript
                .as_ref()
                .is_some_and(tui::transcript::Live::is_fullscreen)
    }

    fn print_fullscreen_turn(&self) {
        if self.fullscreen()
            && let Some(transcript) = &self.transcript
        {
            let _ = transcript.print_unseen(&self.response_line, true);
        }
    }

    pub(super) fn notice(&mut self, heading: &str, text: &str, color: Color) {
        self.end_response();
        self.last_line = LastLine::Other;
        let command = tui::command_output::take_command_row().filter(|_| heading != "You");
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "\r");
        if let Some(command) = command {
            let _ = write!(out, "\r\n{command}\r\n");
        }
        let color_enabled = tui::render::color_enabled();
        for row in tui::render::labelled(
            heading,
            color,
            &tui::safe_text(text),
            tui::render::columns(),
        ) {
            if heading == "You" {
                let (lead, body) = row.split_at(row.len().min(heading.chars().count() + 2));
                let _ = write!(out, "{}", tui::render::styled(lead, color_enabled));
                let _ = tui::write_message_text(&mut out, &tui::render::plain(body), false);
                let _ = write!(out, "\r\n");
            } else {
                let _ = write!(out, "{}\r\n", tui::render::styled(&row, color_enabled));
            }
        }
        let _ = out.flush();
    }

    pub(super) fn tool_line(
        &mut self,
        mark: &str,
        color: Color,
        name: &str,
        target: &str,
        outcome: &str,
    ) {
        self.end_response();
        let mut out = std::io::stdout().lock();
        for row in tool_rows(mark, color, name, target, outcome, tui::render::columns()) {
            let _ = write!(out, "\r{row}\r\n");
        }
        let _ = out.flush();
    }

    pub(super) fn request_notice(&mut self, heading: &str, url: &str) {
        if self.rich && tui::issue_links::request_links_enabled() {
            self.end_response();
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "\r\x1b]8;;{url}\x1b\\");
            let _ = tui::label(&mut out, heading, Color::Green);
            let _ = write!(out, "\x1b]8;;\x1b\\\r\n");
            let _ = out.flush();
        } else if self.rich {
            self.notice(heading, url, Color::Green);
        } else {
            self.end_response();
            eprintln!("{heading}  {url}");
        }
    }

    pub(super) fn stage(&mut self, detail: &str) {
        self.reporter.report(AgentState::Working(detail));
        tui::set_activity(detail);
        if self.rich {
            self.announce("Running", detail, tui::transcript::Tone::Info);
        }
    }
}

pub(super) fn retry_line(
    shown: &mut Option<String>,
    summary: &str,
    attempt: u32,
    attempts: u32,
) -> Option<String> {
    let kind = summary.split(" · ").next().unwrap_or(summary);
    if attempt > 2 && shown.as_deref() == Some(kind) {
        return None;
    }
    *shown = Some(kind.to_owned());
    Some(format!("{summary} · up to {attempts} attempts"))
}

pub(super) fn stop_notice(
    stop: &StopReason,
    report: &str,
    elapsed: &str,
    slash_commands: bool,
    failure_shown: bool,
) -> (&'static str, String) {
    match stop {
        StopReason::Failed(_) if failure_shown => (
            "Failed",
            "The error is shown above. The conversation so far is kept. Send the prompt again, or check /status.".to_owned(),
        ),
        StopReason::ContextExceeded => {
            let reason = report
                .rsplit("\n\n")
                .next()
                .map(first_line)
                .unwrap_or_default();
            let hint = if slash_commands {
                tui::CONTEXT_FULL_HINT
            } else {
                tui::CONTEXT_FULL_RESTART_HINT
            };
            ("Stopped", format!("{reason}\n{hint}"))
        }
        StopReason::Interrupted => {
            let what = match report.lines().next() {
                Some(line) if !line.is_empty() => line,
                _ => "Turn interrupted. Submit a new prompt to continue.",
            };
            let ran = elapsed
                .strip_prefix(" in ")
                .map(|time| format!(" ({time})"))
                .unwrap_or_default();
            ("Interrupted", format!("{what}{ran}"))
        }
        StopReason::MaxTokens => (
            "Stopped",
            "Output limit reached. Send a follow-up to continue.".to_owned(),
        ),
        StopReason::Refusal(_) => (
            "Stopped",
            "The model declined to answer. Rephrase the request and send it again.".to_owned(),
        ),
        StopReason::Failed(reason) => (
            "Failed",
            format!(
                "{}\n{}",
                tui::failure::headline(reason, report),
                tui::failure::describe(reason).action
            ),
        ),
        StopReason::EndTurn => (
            "Stopped",
            "The final report could not be written. See the error above.".to_owned(),
        ),
        StopReason::Other(reason) => (
            "Stopped",
            format!("{reason}\nSend a new prompt to continue, or check /status."),
        ),
        other => (
            "Stopped",
            format!("stopped: {other:?}\nSend a new prompt to continue, or check /status."),
        ),
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

pub(super) fn format_elapsed(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds < 10 {
        format!("{:.1}s", duration.as_secs_f64())
    } else if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

impl Terminal {
    pub(super) fn show_retry(
        &mut self,
        error: &ModelError,
        delay: Duration,
        attempt: u32,
        attempts: u32,
    ) {
        self.clear_advisor_activity();
        if let Some(diagnostics) = &self.model_diagnostics {
            diagnostics.log(crate::model_diagnostics::LogLevel::Warn, "api", || {
                format!(
                    "Retry {attempt} of {attempts} in {} seconds",
                    delay.as_secs()
                )
            });
        }
        if let Some(turn) = &mut self.display_turn {
            turn.message = None;
        }
        if let Some(transcript) = &self.transcript {
            transcript.reset_partial();
        }
        let detail = format!(
            "Model request failed: {error}. Retrying in {}s (attempt {attempt} of {attempts})",
            delay.as_secs()
        );
        self.reporter.report(AgentState::Working(&detail));
        if self.rich {
            tui::set_activity(&format!("Attempt {attempt} of {attempts} after an error"));
            let summary = tui::failure::short(&error.to_string());
            if let Some(line) = retry_line(&mut self.retry_shown, &summary, attempt, attempts) {
                self.announce("Retrying", &line, tui::transcript::Tone::Warning);
            }
        } else {
            eprintln!("\n{}", tui::safe_text(&detail));
        }
    }
}
