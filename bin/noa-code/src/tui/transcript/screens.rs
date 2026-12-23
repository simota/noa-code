use super::Transcript;
use super::section::Kind;
use super::view::{FileLinks, PEER_INBOX_POLL, Panel, View};
use crate::background_sessions::FileLinkClient;
use crate::tui::{InputMode, safe_text, terminal_events as event};
use crate::wall_clock::TimeFormat;
use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{self, Write};
use std::time::Instant;

impl Transcript {
    pub(super) fn help(topic: &str, advisor_enabled: bool) -> Self {
        let width = crossterm::terminal::size()
            .ok()
            .filter(|(width, _)| *width > 1)
            .map_or(79, |(width, _)| usize::from(width - 1));
        Self::help_at(topic, advisor_enabled, width)
    }

    pub(super) fn help_at(topic: &str, advisor_enabled: bool, width: usize) -> Self {
        let mut transcript = Self::default();
        if !topic.is_empty() {
            transcript.push(
                Kind::Attachment,
                "Commands and shortcuts",
                &crate::tui::render::paragraph(
                    &crate::tui::command_help(topic, advisor_enabled),
                    width,
                )
                .join("\n"),
            );
        }
        transcript
    }

    pub(in crate::tui) fn open_help(
        topic: &str,
        skills: &noa_code_tools::ContextFiles,
        mcp: &crate::mcp::Connections,
        advisor_enabled: bool,
    ) -> io::Result<Option<String>> {
        let mut view = View::help(topic, skills, mcp, advisor_enabled);
        view.help_browser = view.help_browser.take().map(|browser| browser.choosable());
        Self::run_view(
            Cow::Owned(Self::help(topic, advisor_enabled)),
            &mut view,
            None,
        )?;
        Ok(view
            .help_browser
            .as_ref()
            .and_then(|browser| browser.chosen())
            .map(str::to_owned))
    }

    pub(super) fn report(body: &str) -> Self {
        let mut transcript = Self::default();
        transcript.push(Kind::Attachment, "", body);
        transcript
    }

    pub(crate) fn open_report(title: &'static str, body: &str) -> io::Result<()> {
        Self::report(body).open_view(View::report(title))
    }

    pub(crate) fn preview_session(
        saved: &noa_code_agent::SavedSession,
        rich: bool,
    ) -> io::Result<()> {
        let transcript = Self::from_saved(saved);
        if rich {
            transcript.open_view(View::report("Session preview"))
        } else {
            writeln!(io::stderr().lock(), "{}", transcript.plain_text())
        }
    }

    pub(crate) fn open_context(report: crate::context_view::TerminalReport) -> io::Result<()> {
        let panel = Panel::context(report);
        panel.content.open_view(panel.view)
    }

    pub(super) fn plain_text(&self) -> String {
        self.plain_text_with_format(&self.presentation.time_format)
    }

    pub(super) fn plain_text_with_format(&self, format: &TimeFormat) -> String {
        use std::fmt::Write as _;

        let mut text = String::from("noa-code conversation\n");
        for section in &self.sections {
            let _ = write!(
                text,
                "\n{}\n{}\n",
                section.display_title(format),
                section.body
            );
        }
        if !self.partial.is_empty() {
            let _ = writeln!(
                text,
                "\nAssistant · streaming\n{}",
                safe_text(&self.partial)
            );
        }
        text
    }

    pub(in crate::tui) fn open_view(&self, mut view: View) -> io::Result<()> {
        Self::run_view(Cow::Borrowed(self), &mut view, None)
    }

    pub(in crate::tui) fn open_attached_view(
        mut view: View,
        file_links: FileLinkClient,
        mut refresh: impl FnMut() -> io::Result<Option<Self>>,
    ) -> io::Result<HashSet<String>> {
        view.file_links = Some(FileLinks::Attached(Box::new(file_links)));
        let initial = refresh()?.unwrap_or_default();
        Self::run_view(Cow::Owned(initial), &mut view, Some(&mut refresh))?;
        let Some(FileLinks::Attached(file_links)) = view.file_links else {
            unreachable!("attached transcript file links");
        };
        Ok(file_links.into_pending())
    }

    fn run_view(
        mut transcript: Cow<'_, Self>,
        view: &mut View,
        mut refresh: Option<&mut dyn FnMut() -> io::Result<Option<Self>>>,
    ) -> io::Result<()> {
        let _mode = InputMode::enter()?;
        let mut last_refresh = Instant::now();
        view.draw(&transcript)?;
        loop {
            let mut changed = false;
            if let Some(refresh) = refresh.as_deref_mut()
                && last_refresh.elapsed() >= PEER_INBOX_POLL
            {
                last_refresh = Instant::now();
                if let Some(updated) = refresh()? {
                    transcript = Cow::Owned(updated);
                    changed = true;
                }
            }
            let peers_changed = view.refresh_peer_inbox(transcript.message_index);
            if view.poll_links() || peers_changed || changed {
                view.draw(&transcript)?;
            }
            let wait = [
                view.event_wait(),
                refresh.is_some().then_some(PEER_INBOX_POLL),
            ]
            .into_iter()
            .flatten()
            .min();
            if let Some(wait) = wait
                && !event::poll(wait)?
            {
                if view.expire_shortcut() {
                    view.draw(&transcript)?;
                }
                continue;
            }
            if let Some(action) = view.event(event::read()?)? {
                if !view.apply(&transcript, action)? {
                    return Ok(());
                }
                view.draw(&transcript)?;
            }
        }
    }
}
