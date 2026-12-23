use super::View;
use crate::tui::copy::Screen;
use crate::tui::keybindings::TranscriptKey;
use crate::tui::transcript::rows::{RowPosition, TranscriptRow};
use crate::tui::transcript::section::{Detail, Kind};
use crate::tui::transcript::wrap::wrap;
use crate::tui::transcript::{Transcript, search};
use crate::tui::{clip_with_ellipsis, file_preview, label, mouse};
use crossterm::cursor::{Hide, MoveTo};
use crossterm::style::Color;
use crossterm::terminal::{
    self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
};
use crossterm::{execute, queue};
use std::borrow::Cow;
use std::io::{self, Write};

type DisclosureRow = (usize, usize, usize);

impl View {
    pub(in crate::tui::transcript) fn draw(&mut self, transcript: &Transcript) -> io::Result<()> {
        if self.native_scrollback {
            return Ok(());
        }
        self.refresh_peer_inbox(transcript.message_index);
        if self.screen.is_none() {
            if self.report_title.is_none()
                && self.scroll_speed.is_none()
                && let Some(notice) = self.keys.refresh_notice()
            {
                self.notice = Some(notice);
            }
            self.screen = Some(Screen);
            let mut out = io::stdout().lock();
            queue!(out, EnterAlternateScreen, Hide)?;
            self.mouse = mouse::Capture::start(&mut out, false, &self.wheel)?;
            out.flush()?;
        }
        let mut frame = Vec::new();
        self.draw_screen(transcript, &mut frame, terminal::size().unwrap_or((80, 24)))?;
        let mut out = io::stdout().lock();
        out.write_all(&frame)?;
        out.flush()
    }

    pub(in crate::tui::transcript) fn draw_screen(
        &mut self,
        transcript: &Transcript,
        mut out: &mut impl Write,
        (width, height): (u16, u16),
    ) -> io::Result<()> {
        let width = if width == 0 {
            79
        } else {
            usize::from(width.saturating_sub(1).max(1))
        };
        let height = if height == 0 { 24 } else { usize::from(height) };
        if let Some(browser) = &mut self.help_browser {
            return browser.draw(out, width, height, &self.keys, self.notice.as_deref());
        }
        let help_rows = if self.help && height >= 6 { 3 } else { 0 };
        let space = height.saturating_sub(2 + help_rows);
        let clicks = self.search.is_some()
            && self
                .mouse
                .as_ref()
                .is_some_and(mouse::Capture::clicks_enabled);
        let disclosure = clicks && !self.full && width >= 5;
        let links = file_preview::Links {
            enabled: clicks,
            files: self.file_links.is_some() && file_preview::available(),
            ..file_preview::Links::default()
        };
        let mut matches = self.search.as_ref().and_then(search::Search::matches);
        let (mut rows, controls) =
            self.section_rows(transcript, width, (disclosure, links), matches.as_mut())?;
        self.total = rows.len();
        let active = self
            .search
            .as_mut()
            .and_then(|search| search.reveal(matches.as_ref(), &mut self.top, space));
        let bottom = rows.len().saturating_sub(space);
        let start = self.top.unwrap_or(bottom).min(bottom);
        let end = (start + space).min(rows.len());
        self.shown = start..end;
        self.link_mouse.frame(
            1,
            rows[self.shown.clone()]
                .iter()
                .map(|row| row.links.as_slice()),
        );
        self.disclosures.clear();
        self.disclosures.extend(
            controls
                .into_iter()
                .filter(|(row, _, _)| self.shown.contains(row))
                .map(|(row, group, section)| ((row - start + 1) as u16, group, section)),
        );
        let hover = self.message_hover.frame(
            &mut rows[self.shown.clone()],
            1,
            width,
            self.search.is_some(),
        );
        if let Some(selection) = &mut self.selection {
            selection.frame(
                1,
                width,
                self.shown
                    .clone()
                    .map(|index| (RowPosition::line(index), rows[index].text.as_str())),
            );
        }

        queue!(out, BeginSynchronizedUpdate, Hide, MoveTo(0, 0))?;
        if let Some(mouse) = &mut self.mouse {
            mouse.set_hover(out, hover)?;
        }
        let heading = self.heading();
        let title = format!(
            "{heading} · {}–{} / {}",
            (start + 1).min(end),
            end,
            rows.len()
        );
        label(&mut out, &clip_with_ellipsis(&title, width), Color::Cyan)?;
        queue!(out, Clear(ClearType::UntilNewLine))?;
        for (index, row) in rows[self.shown.clone()].iter().enumerate() {
            write!(out, "\r\n")?;
            let text =
                self.selection
                    .as_ref()
                    .map_or(Cow::Borrowed(row.text.as_str()), |selection| {
                        selection.highlight(
                            (index + 1) as u16,
                            &row.text,
                            row.background,
                            self.search.is_some(),
                        )
                    });
            let matched = active.is_some_and(|active| active.contains(&(start + index)));
            if matched {
                write!(out, "\x1b[4m")?;
            }
            row.write(out, &text)?;
            if matched {
                write!(out, "\x1b[24m")?;
            }
            queue!(out, Clear(ClearType::UntilNewLine))?;
        }
        for row in self.shown.len()..space {
            queue!(
                out,
                MoveTo(0, (row + 1) as u16),
                Clear(ClearType::UntilNewLine)
            )?;
        }
        if help_rows > 0 {
            self.draw_help(out, width, height)?;
        }
        if height > 1 {
            queue!(out, MoveTo(0, (height - 1) as u16))?;
            if self.notice.is_none()
                && let Some(search) = &self.search
            {
                search.draw_footer(out, width, height, matches.as_ref())?;
                return execute!(out, EndSynchronizedUpdate);
            }
            let hint = self.footer_hint();
            label(
                &mut out,
                &crate::tui::text::fit_hint(&hint, width),
                Color::Grey,
            )?;
            queue!(out, Clear(ClearType::UntilNewLine))?;
        }
        execute!(out, EndSynchronizedUpdate)
    }

    fn section_rows(
        &mut self,
        transcript: &Transcript,
        width: usize,
        (disclosure, links): (bool, file_preview::Links),
        mut matches: Option<&mut search::Matches>,
    ) -> io::Result<(Vec<TranscriptRow>, Vec<DisclosureRow>)> {
        let mut rows = Vec::new();
        let mut controls = Vec::new();
        if let Some((summary, grid)) = &self.context_grid {
            let mut plain = Vec::new();
            wrap(summary, width, None, &mut plain);
            grid.write_rows(width, &mut plain)?;
            rows.extend(plain.into_iter().map(TranscriptRow::from));
        }
        self.prompts.clear();
        for (index, section) in transcript.sections.iter().enumerate() {
            if section.kind.is_prompt() {
                self.prompts.push(rows.len());
            }
            if self.reveal == Some(index) {
                self.top = Some(rows.len());
            }
            let expanded = section
                .disclosure
                .filter(|_| disclosure && section.kind != Kind::PeerMessage)
                .map(|group| {
                    controls.push((rows.len(), group, index));
                    self.expanded.contains(&group) != section.open_by_default()
                });
            section.append_rows(
                &mut rows,
                width,
                Detail {
                    full: self.full,
                    reveal_advice: true,
                    expanded,
                    links,
                    ..Detail::default()
                },
                &transcript.presentation,
                matches.as_deref_mut(),
            );
        }
        self.reveal = None;
        if !transcript.partial.is_empty() {
            transcript.append_partial(&mut rows, width, links, self.full, matches.as_deref_mut());
        }
        if let Some(activity) = &transcript.advisor_activity {
            rows.push(TranscriptRow::new(
                clip_with_ellipsis(activity, width),
                Some(Color::Grey),
            ));
        }
        for section in self.waiting_peer_sections() {
            section.append_rows(
                &mut rows,
                width,
                Detail::default(),
                &transcript.presentation,
                matches.as_deref_mut(),
            );
        }
        if rows.is_empty() {
            rows.push(TranscriptRow::new(
                clip_with_ellipsis("No conversation yet.", width),
                None,
            ));
        } else if rows.last().is_some_and(|row| row.text.is_empty()) {
            rows.pop();
        }
        Ok((rows, controls))
    }

    fn heading(&self) -> Cow<'_, str> {
        self.scroll_speed.as_ref().map_or_else(
            || {
                self.report_title
                    .or(self.subagent_label.as_deref())
                    .unwrap_or("Conversation")
                    .into()
            },
            |dialog| Cow::Owned(dialog.title(&self.wheel)),
        )
    }

    fn footer_hint(&self) -> Cow<'_, str> {
        if let Some(notice) = &self.notice {
            Cow::Borrowed(notice.as_str())
        } else if self.scroll_speed.is_some() {
            Cow::Borrowed("Wheel previews · ←/→ adjust · r auto · Enter saves · Esc cancels")
        } else if self.help_report {
            Cow::Owned(format!(
                "↑↓ scroll · PgUp/PgDn page · {} closes",
                self.keys.help_dismiss_hint()
            ))
        } else if self.report_title.is_some() {
            Cow::Borrowed("↑↓ scroll · PgUp/PgDn page · Esc closes")
        } else if self.subagent_label.is_some() && self.side_questions {
            Cow::Borrowed("Enter sends a follow-up · /btw side question · Ctrl+O back")
        } else if self.subagent_label.is_some() {
            Cow::Borrowed("Enter sends a follow-up · Ctrl+O back")
        } else if self.side_questions {
            Cow::Borrowed("/btw side question · Ctrl+O back")
        } else if let Some(key) = self.keys.transcript_hint(TranscriptKey::ToggleShowAll) {
            let action = if self.full { "collapse" } else { "expand" };
            Cow::Owned(format!("Ctrl+O back · {key} {action} tool output"))
        } else {
            Cow::Borrowed("Ctrl+O back")
        }
    }

    fn draw_help(&self, mut out: &mut impl Write, width: usize, height: usize) -> io::Result<()> {
        let exit = self
            .keys
            .transcript_hint(TranscriptKey::Exit)
            .map_or_else(|| "Ctrl+O".into(), |keys| format!("{keys} / Ctrl+O"));
        let search = format!("/ search  ·  n/N jump  ·  {exit} leave");
        let help = [
            "j/k or ↑↓ scroll  ·  Ctrl+U/D half page  ·  Space/b page  ·  g/G first/last",
            "{ } jump between prompts  ·  [ write to scrollback  ·  v open in editor",
            search.as_str(),
        ];
        for (index, line) in help.iter().enumerate() {
            queue!(out, MoveTo(0, (height - 4 + index) as u16))?;
            label(&mut out, &clip_with_ellipsis(line, width), Color::Grey)?;
            queue!(out, Clear(ClearType::UntilNewLine))?;
        }
        Ok(())
    }
}
