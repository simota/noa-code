use std::borrow::Cow;
use std::io::{self, Write};

use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::style::{Color, SetBackgroundColor};
use unicode_width::UnicodeWidthStr;

use super::{PICKER, Panel, PanelRows};
use crate::tui::{clip_with_ellipsis, label, safe_line, safe_text, styled_label, theme};

impl Panel {
    pub(in crate::tui) fn paint(
        &mut self,
        mut out: &mut impl Write,
        x: u16,
        width: u16,
        height: u16,
    ) -> io::Result<()> {
        let background = theme::custom_color(theme::Token::ComposerSidebarBackground)
            .filter(|_| crate::tui::colors_enabled());
        if let Some(background) = background {
            queue!(out, SetBackgroundColor(background))?;
            let fill = " ".repeat(usize::from(width));
            for row in 0..height {
                queue!(out, MoveTo(x, row))?;
                write!(out, "{fill}")?;
            }
            queue!(out, SetBackgroundColor(Color::Reset))?;
        }
        for row in 0..height {
            queue!(out, MoveTo(x - 2, row))?;
            label(out, "│", Color::DarkGrey)?;
        }
        let mut row = |y, text: &str, color| {
            queue!(out, MoveTo(x, y))?;
            let clipped = if text.contains('\x1b') {
                Cow::Borrowed(text)
            } else {
                Cow::Owned(clip_with_ellipsis(text, usize::from(width)))
            };
            styled_label(&mut out, &clipped, theme::color(color), background)
        };
        if let Some(preview) = self.preview.as_ref().filter(|preview| preview.permitted()) {
            return preview.paint(width, height, row);
        }
        row(0, &self.heading(width), Color::Cyan)?;
        if self.picking() {
            for (line, (_, option)) in self
                .picker
                .rows(usize::from(height.saturating_sub(2)))
                .enumerate()
            {
                row(line as u16 + 1, &option, Color::White)?;
            }
            return row(
                height - 1,
                "↑↓ select source · Enter open · Esc back",
                Color::Grey,
            );
        }
        let rows = self.rows(height);
        if let Some(index) = rows.hidden {
            let count = self.hidden();
            let noun = if count == 1 { "file" } else { "files" };
            let action = if self.show_hidden { "hide" } else { "show" };
            row(
                index,
                &format!("{count} test or generated {noun} ({action})"),
                Color::Grey,
            )?;
        }
        if let Some(index) = rows.earlier {
            let earlier = self.earlier();
            let noun = if earlier == 1 { "file" } else { "files" };
            let action = if self.show_earlier { "hide" } else { "show" };
            row(
                index,
                &format!("{earlier} {noun} changed before this session ({action})"),
                Color::Grey,
            )?;
        }
        let Some(file) = self.files().nth(self.selected) else {
            let mut lines = Vec::new();
            crate::tui::transcript::wrap(
                &safe_text(self.empty_notice(&rows)),
                usize::from(width),
                Some(Color::Grey),
                &mut lines,
            );
            for (index, (line, color)) in lines
                .into_iter()
                .take(usize::from(height.saturating_sub(rows.patch)))
                .enumerate()
            {
                row(
                    index as u16 + rows.patch,
                    &line,
                    color.unwrap_or(Color::Grey),
                )?;
            }
            return Ok(());
        };
        let patch_row = rows.patch;
        for (line, file) in self
            .files()
            .skip(rows.files.start)
            .take(rows.files.len())
            .enumerate()
        {
            let index = rows.files.start + line;
            let marker = if index == self.selected { "›" } else { " " };
            let counts = format!(" +{} -{}", file.added, file.removed);
            let name = clip_with_ellipsis(
                &file.path,
                usize::from(width).saturating_sub(counts.width() + 2),
            );
            row(
                line as u16 + 1,
                &format!("{marker} {name}{counts}"),
                if index == self.selected {
                    Color::Cyan
                } else {
                    Color::Grey
                },
            )?;
        }
        let first = patch_row + 1;
        let capacity = usize::from(height.saturating_sub(first + 1));
        let start = self
            .patch_offset
            .min(file.lines.len().saturating_sub(capacity));
        let ask = if self.picker.turn == 0 {
            self.ask_label(file)
        } else {
            ""
        };
        let name = clip_with_ellipsis(&file.path, usize::from(width).saturating_sub(ask.len() + 1));
        let gap = usize::from(width).saturating_sub(name.width() + ask.len());
        row(
            patch_row,
            &format!("{name}{}{ask}", " ".repeat(gap)),
            Color::White,
        )?;
        row(
            height - 1,
            "Alt+↑↓ file · Alt+PgUp/PgDn patch",
            Color::DarkGrey,
        )?;
        for (line, patch) in file.lines.iter().skip(start).take(capacity).enumerate() {
            queue!(out, MoveTo(x, first + line as u16))?;
            patch.write(
                out,
                usize::from(width),
                Some(Color::Grey),
                false,
                background,
            )?;
        }
        self.patch_offset = start;
        Ok(())
    }

    fn heading(&self, width: u16) -> String {
        let title = self
            .contents()
            .map_or(crate::review::comparison::HEAD_TITLE, |files| {
                files.title.as_str()
            });
        let title = safe_line(title);
        let title = if self.paused {
            format!("{title} · paused")
        } else {
            title
        };
        let control = if self.picker.turns.is_empty() {
            String::new()
        } else {
            format!("{PICKER} ")
        };
        let title = clip_with_ellipsis(
            &title,
            usize::from(width).saturating_sub(control.width() + 2),
        );
        format!(
            "{title}{}{control}×",
            " ".repeat(usize::from(width).saturating_sub(title.width() + control.width() + 1))
        )
    }

    fn empty_notice(&self, rows: &PanelRows) -> &str {
        match &self.snapshot {
            Some(Ok(_)) if rows.hidden.is_some() || rows.earlier.is_some() => {
                "All changed files are collapsed."
            }
            Some(Ok(_)) => "No changes.",
            _ if self.paused => "Waiting for Git to finish…",
            Some(Err(error)) => error,
            None if self.picker.turn != 0 => "Reading turn edits…",
            None => "Reading working tree…",
        }
    }
}
