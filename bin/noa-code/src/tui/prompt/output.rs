use super::{Prompt, PromptDisplay};
use crate::tui::text::{clip_with_ellipsis, label};
use crate::tui::{
    copy, diff_panel, file_preview, history_search, mouse, surface, terminal_options, transcript,
};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::Color;
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen};
use std::borrow::Cow;
use std::io::{self, Write};
use std::sync::Mutex;
use unicode_width::UnicodeWidthStr;

fn fullscreen_heading(width: usize, conversation: bool) -> String {
    let available = if surface::enabled(width) {
        width - 15
    } else {
        width
    };
    let hints = [
        "Fullscreen · PgUp/PgDn scroll · Ctrl+O transcript · Alt+O expand",
        "Fullscreen · Ctrl+O transcript · Alt+O expand",
        "Fullscreen · Ctrl+O transcript",
        "Fullscreen · Ctrl+O log",
        "Fullscreen",
    ];
    hints
        .into_iter()
        .skip(usize::from(conversation))
        .find(|hint| hint.width() <= available)
        .map_or_else(
            || clip_with_ellipsis("Fullscreen", available),
            str::to_owned,
        )
}

#[test]
fn fullscreen_shortcuts_fit_without_partial_key_names() {
    for width in 10..120 {
        let heading = fullscreen_heading(width, false);
        let badge = if surface::enabled(width) { 15 } else { 0 };
        assert!(heading.width() + badge <= width);
        assert!(!heading.contains('…'));
    }
    assert!(fullscreen_heading(48, true).contains("Ctrl+O"));
    assert!(fullscreen_heading(80, false).contains("PgUp/PgDn scroll"));
    assert_eq!(
        fullscreen_heading(80, true),
        "Fullscreen · Ctrl+O transcript · Alt+O expand"
    );
}

impl Prompt {
    pub(super) fn draw_output(
        &mut self,
        width: usize,
        log_rows: u16,
        search: Option<&history_search::Search>,
        landing: Option<&super::StatusLine<'_>>,
        metrics: Option<&serde_json::Value>,
    ) -> io::Result<bool> {
        if self.alternate_screen.is_none() {
            self.alternate_screen = Some(copy::Screen);
            queue!(self.out, EnterAlternateScreen)?;
            self.mouse = mouse::Capture::start(&mut self.out, false, &self.wheel)?;
        }
        self.diff_region = None;
        self.previous_prompt = None;
        self.disclosures.clear();
        if let Some(search) = search {
            self.draw_history_search(search, width, log_rows)?;
            return Ok(false);
        }
        let panel = self.diff_panel().cloned();
        let sidebar = diff_panel::region(self.size.0, log_rows);
        self.diff_region = sidebar.filter(|_| {
            panel
                .as_ref()
                .is_some_and(|panel| panel.lock().expect("diff panel").visible())
        });
        let display = self.display.as_ref().expect("alternate screen content");
        let inspector = metrics.filter(|input| {
            matches!(display, PromptDisplay::Fullscreen { .. })
                && self.diff_region.is_none()
                && surface::show_inspector(width, log_rows, input)
        });
        let width = self.diff_region.map_or_else(
            || {
                if inspector.is_some() {
                    width - surface::INSPECTOR_WIDTH
                } else {
                    width
                }
            },
            |(x, _, _)| usize::from(x - 2),
        );
        let notice = match display {
            PromptDisplay::Focus(_, notice, _) | PromptDisplay::Fullscreen { notice, .. } => notice,
        };
        let mut headings = Vec::new();
        if let Some(notice) = notice {
            let notice = if matches!(display, PromptDisplay::Focus(..)) {
                Cow::Owned(format!("Focus · {notice}"))
            } else {
                Cow::Borrowed(notice.as_str())
            };
            transcript::wrap_words(&notice, width, Some(Color::Cyan), &mut headings);
            headings.truncate(usize::from(log_rows.saturating_sub(1).max(1)));
        }
        let mut headings: Vec<_> = headings
            .into_iter()
            .map(transcript::TranscriptRow::from)
            .collect();
        let heading_count = headings.len().max(1);
        let available = usize::from(log_rows).saturating_sub(heading_count);
        self.jump_to_bottom = None;
        self.output_height = available;
        let mut dashboard = None;
        let (mut rows, positions) = match display {
            PromptDisplay::Focus(content, _, _) => focus_rows(
                content,
                (width, available),
                &mut self.focus_offset,
                &mut headings,
            ),
            PromptDisplay::Fullscreen {
                transcript,
                verbose,
                scroll,
                auto_scroll,
                ..
            } => {
                let show_navigation = available > 1;
                self.output_height = available - usize::from(show_navigation);
                let frame = transcript
                    .as_ref()
                    .map_or_else(Default::default, |transcript| {
                        let clicks = self
                            .mouse
                            .as_ref()
                            .is_some_and(mouse::Capture::clicks_enabled);
                        fullscreen_frame(
                            transcript,
                            scroll,
                            (clicks, sidebar.is_some()),
                            (width, self.output_height),
                            (*verbose, *auto_scroll),
                        )
                    });
                let jump = if show_navigation {
                    frame.jump_label(width, self.bottom_hint.as_deref())
                } else {
                    None
                };
                let mut rows = frame.rows;
                if rows.is_empty()
                    && available >= 9
                    && surface::enabled(width)
                    && let Some(status) = landing.filter(|s| s.state.history.0.is_empty())
                {
                    dashboard = Some(status);
                } else if rows.is_empty() && available > 0 {
                    rows.push(transcript::TranscriptRow::new(
                        clip_with_ellipsis("No conversation yet.", width),
                        None,
                    ));
                }
                if headings.is_empty() {
                    if let Some((position, title)) = frame.previous_prompt {
                        self.previous_prompt = Some((title.width(), position));
                        headings.push(transcript::TranscriptRow::new(title, Some(Color::Grey)));
                    } else {
                        headings.push(transcript::TranscriptRow::new(
                            fullscreen_heading(width, !frame.positions.is_empty()),
                            Some(Color::Cyan),
                        ));
                    }
                }
                if let Some(button) = jump {
                    self.jump_to_bottom = Some((log_rows - 1, button.width()));
                    rows.resize_with(available.saturating_sub(1), Default::default);
                    rows.push(transcript::TranscriptRow::new(button, Some(Color::Cyan)));
                }
                (rows, frame.positions)
            }
        };
        let hover = self
            .message_hover
            .frame(&mut rows, heading_count, width, log_rows > 0);
        self.disclosures
            .extend(
                positions
                    .iter()
                    .zip(&rows)
                    .enumerate()
                    .filter_map(|(y, (&position, row))| {
                        Some(((heading_count + y) as u16, row.disclosure?, position))
                    }),
            );
        self.links.frame(
            heading_count as u16,
            rows.iter().map(|row| row.links.as_slice()),
        );
        let mut selection = self.selection.lock().expect("mouse selection");
        selection.frame(
            heading_count as u16,
            width,
            positions
                .into_iter()
                .zip(rows.iter().map(|row| row.text.as_str())),
        );
        let mut lines = vec![Vec::new(); usize::from(log_rows)];
        for (row, (out, line)) in lines
            .iter_mut()
            .zip(headings.iter().chain(&rows))
            .enumerate()
        {
            let text = selection.highlight(row as u16, &line.text, line.background, true);
            if row == 0 && surface::enabled(width) && text.starts_with("Fullscreen ·") {
                surface::badge(out, " ◆  noa-code ", crate::tui::theme::color(Color::Cyan))?;
                label(
                    out,
                    &format!("  {}", clip_with_ellipsis(&text, width - 15)),
                    Color::Grey,
                )?;
            } else {
                line.write(out, &text)?;
            }
        }
        drop(selection);
        let mut overlay = Vec::new();
        if let Some(input) = inspector {
            surface::inspector(&mut overlay, width as u16, log_rows, input)?;
        }
        if let Some(status) = dashboard {
            let mut fields = String::new();
            if !terminal_options::options().hide_cwd {
                fields.push_str(&format!(
                    "Workspace  {}\n",
                    status.workspace.replace(char::is_control, " ")
                ));
            }
            fields.push_str(&format!(
                "Access     {}\nModel      {}\nSaving     {}",
                status.permissions,
                status.model.replace(char::is_control, " "),
                if status.state.journal.is_saved() {
                    "Recording to file"
                } else {
                    "In memory"
                }
            ));
            let mut view = Vec::new();
            surface::dashboard(
                &mut view,
                width,
                concat!("noa-code  v", env!("CARGO_PKG_VERSION")),
                &fields,
                true,
            )?;
            let top = heading_count + (available - 7) / 2;
            let left = width.saturating_sub(116) / 2;
            for (offset, line) in String::from_utf8(view)
                .expect("dashboard text")
                .lines()
                .enumerate()
            {
                if let Some(out) = lines.get_mut(top + offset) {
                    write!(out, "{:left$}{line}", "")?;
                }
            }
        }
        if let (Some(panel), Some((x, width, height))) = (panel, self.diff_region) {
            panel
                .lock()
                .expect("diff panel")
                .paint(&mut overlay, x, width, height)?;
        }
        self.update_rows(lines, overlay)?;
        Ok(hover)
    }

    fn draw_history_search(
        &mut self,
        search: &history_search::Search,
        width: usize,
        log_rows: u16,
    ) -> io::Result<()> {
        self.links = Default::default();
        self.message_hover = Default::default();
        let mut lines = vec![Vec::new(); usize::from(log_rows)];
        for (out, (line, color)) in lines
            .iter_mut()
            .zip(search.rows(width, usize::from(log_rows)).iter())
        {
            if let Some(color) = color {
                label(out, line, *color)?;
            } else {
                write!(out, "{line}")?;
            }
        }
        self.update_rows(lines, Vec::new())
    }

    fn update_rows(&mut self, lines: Vec<Vec<u8>>, overlay: Vec<u8>) -> io::Result<()> {
        if self.output_overlay != overlay {
            self.output_rows.clear();
        }
        paint_rows(&mut self.out, &self.output_rows, &lines, &overlay)?;
        self.output_rows = lines;
        self.output_overlay = overlay;
        Ok(())
    }
}

fn paint_rows(
    out: &mut impl Write,
    previous: &[Vec<u8>],
    lines: &[Vec<u8>],
    overlay: &[u8],
) -> io::Result<()> {
    let mut changed = false;
    for (row, line) in lines.iter().enumerate() {
        if previous.get(row) == Some(line) {
            continue;
        }
        changed = true;
        queue!(out, MoveTo(0, row as u16))?;
        out.write_all(line)?;
        queue!(out, Clear(ClearType::UntilNewLine))?;
    }
    if changed {
        out.write_all(overlay)?;
    }
    Ok(())
}

#[test]
fn unchanged_rows_stay_visible_and_shorter_rows_erase_only_the_tail() {
    let mut out = Vec::new();
    let old = [b"stable".to_vec(), b"longer".to_vec(), b"deleted".to_vec()];
    let new = [b"stable".to_vec(), b"new".to_vec(), Vec::new()];
    paint_rows(&mut out, &old, &new, b"sidebar").unwrap();
    assert_eq!(out, b"\x1b[2;1Hnew\x1b[K\x1b[3;1H\x1b[Ksidebar");
    out.clear();
    paint_rows(&mut out, &new, &new, b"sidebar").unwrap();
    assert!(out.is_empty());
}

fn focus_rows(
    content: &transcript::FocusContent,
    (width, available): (usize, usize),
    focus_offset: &mut usize,
    headings: &mut Vec<transcript::TranscriptRow>,
) -> (Vec<transcript::TranscriptRow>, Vec<transcript::RowPosition>) {
    let mut rows = content.rows(width).into_iter();
    let title = rows.next().expect("focus title");
    if headings.is_empty() {
        headings.push(title);
    }
    let bottom = rows.len().saturating_sub(available);
    *focus_offset = (*focus_offset).min(bottom);
    let start = bottom - *focus_offset;
    let positions = (start..rows.len())
        .take(available)
        .map(transcript::RowPosition::line)
        .collect();
    (
        rows.skip(start).take(available).collect::<Vec<_>>(),
        positions,
    )
}

fn fullscreen_frame(
    transcript: &transcript::Live,
    scroll: &Mutex<transcript::FullscreenScroll>,
    (clicks, sidebar): (bool, bool),
    size: (usize, usize),
    (verbose, auto_scroll): (bool, bool),
) -> transcript::FullscreenRows {
    let mut scroll = scroll.lock().expect("fullscreen scroll");
    scroll.disclosure_enabled = clicks;
    scroll.render_every_message = terminal_options::options().virtual_scroll_disabled;
    let files = file_preview::available();
    scroll.links = file_preview::Links {
        enabled: scroll.disclosure_enabled,
        files,
        preview: files && sidebar,
        ..file_preview::Links::default()
    };
    transcript.fullscreen_rows(size, verbose, auto_scroll, &mut scroll)
}
