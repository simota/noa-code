use super::{DraftFrame, DraftRegion, Prompt};
use crate::tui::editor::{DraftLayout, Editor};
use crate::tui::input_mode::prompt_size;
use crate::tui::prompt_hints::{interrupt_hint, prompt_hint, working_hint, working_verb_hint};
use crate::tui::prompt_keys::PromptMode;
use crate::tui::status::StatusLine;
use crate::tui::task::ultrathink_keyword;
use crate::tui::text::{clip, clip_with_ellipsis, label, label_in_color, wrap_hint};
use crate::tui::{
    completion, history_search, mod_band, mouse, spellcheck, status, status_command, surface,
    theme, transcript, working,
};
use crossterm::cursor::{MoveTo, MoveToColumn, MoveUp, RestorePosition, SavePosition};
use crossterm::style::{Attribute, Color, ResetColor, SetAttribute};
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use crossterm::{execute, queue};
use noa_code_core::StopReason;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Default)]
pub(super) struct HeldFrame(Arc<Mutex<Vec<u8>>>);

#[derive(Default)]
pub(super) struct Panel {
    content: Vec<u8>,
    cursor: (u16, u16),
}

impl Panel {
    fn update(
        &mut self,
        held: &HeldFrame,
        start: usize,
        cursor: (u16, u16),
        can_skip: bool,
    ) -> io::Result<bool> {
        let mut bytes = held.0.lock().expect("held frame");
        let content = &bytes[start..];
        let previous = std::mem::replace(&mut self.cursor, cursor);
        if self.content != content {
            self.content.clear();
            self.content.extend_from_slice(content);
            return Ok(false);
        }
        if !can_skip {
            return Ok(false);
        }
        bytes.clear();
        if previous != cursor {
            queue!(bytes, MoveTo(cursor.0, cursor.1))?;
        }
        Ok(true)
    }
}

impl HeldFrame {
    fn position(&self) -> usize {
        self.0.lock().expect("held frame").len()
    }

    pub(super) fn emit(&self, out: &mut dyn Write) -> io::Result<()> {
        let frame = std::mem::take(&mut *self.0.lock().expect("held frame"));
        out.write_all(&frame)?;
        out.flush()
    }
}

impl Write for HeldFrame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().expect("held frame").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type FrameParts<'a, 'b> = (
    Option<&'a StatusLine<'b>>,
    Option<&'a status_command::Frame<'b>>,
    Option<&'a working::WorkingFooter<'b>>,
);

const FRAMED_HEIGHT: u16 = 4;

enum ActivityTitle {
    Detailed(String),
    Time(String),
}

fn activity_title(detail: &str, seconds: u64, room: usize) -> ActivityTitle {
    let time = working::elapsed(seconds);
    let text = clip_with_ellipsis(
        &detail.replace(char::is_control, " "),
        room.saturating_sub(time.width() + 5).min(50),
    );
    if text.width() < detail.width().min(12) {
        ActivityTitle::Time(time)
    } else {
        ActivityTitle::Detailed(format!("{text} · {time}"))
    }
}

fn agent_badge(mode: PromptMode, last_stop: Option<&StopReason>) -> (&'static str, Color) {
    match mode {
        PromptMode::Working => (" ▶ RUNNING ", Color::Green),
        PromptMode::Reply => (" ◇ WAITING ", Color::Yellow),
        PromptMode::ContextFull | PromptMode::ContextFullWithoutCommands => {
            (" ■ STOPPED ", Color::Yellow)
        }
        PromptMode::Task | PromptMode::TaskWithoutCommands => match last_stop {
            Some(StopReason::Failed(_) | StopReason::Other(_)) => (" ■ STOPPED ", Color::Red),
            Some(
                StopReason::Interrupted
                | StopReason::MaxTokens
                | StopReason::Refusal(_)
                | StopReason::ContextExceeded,
            ) => (" ■ STOPPED ", Color::Yellow),
            _ => (" ○ IDLE    ", Color::Grey),
        },
    }
}

impl Prompt {
    pub(in crate::tui) fn pause_inline(&mut self) -> io::Result<()> {
        queue!(self.out, BeginSynchronizedUpdate)?;
        self.inline_paused = true;
        self.clear(prompt_size())
    }

    pub(super) fn draw_frame(
        &mut self,
        editor: &Editor,
        mode: PromptMode,
        parts: FrameParts<'_, '_>,
        completions: completion::Suggestions<'_>,
        override_hint: Option<&str>,
    ) -> io::Result<DraftLayout> {
        let held = HeldFrame::default();
        let target = std::mem::replace(&mut self.out, Box::new(held.clone()));
        let painted = self.paint_frame(editor, mode, parts, completions, override_hint, &held);
        self.out = target;
        held.emit(&mut self.out)?;
        painted
    }

    fn paint_frame(
        &mut self,
        editor: &Editor,
        mode: PromptMode,
        (status, command, working): FrameParts<'_, '_>,
        completions: completion::Suggestions<'_>,
        override_hint: Option<&str>,
        held: &HeldFrame,
    ) -> io::Result<DraftLayout> {
        self.theme_revision = theme::revision();
        let (columns, height) = prompt_size();
        let search = editor.history_search.as_ref();
        let history_preview = search.map(history_search::Search::preview);
        let (editor, override_hint) = history_preview
            .as_ref()
            .map_or((editor, override_hint), |(preview, hint)| {
                (preview, Some(hint.as_str()))
            });
        let line_width = usize::from(columns - 1);
        let completion_hint;
        let mut hint_color = Color::Grey;
        let visual = editor.vim_visual_range();
        let suggestions = override_hint
            .is_none()
            .then(|| {
                completions.line(
                    editor,
                    line_width,
                    self.fullscreen(),
                    self.completion_hint.as_deref(),
                )
            })
            .flatten();
        let menu_entries = match completions {
            completion::Suggestions::Menu(entries, selected) if override_hint.is_none() => {
                Some((entries, selected))
            }
            _ => None,
        };
        let ghost = override_hint
            .is_none()
            .then(|| {
                completions
                    .ghost(self.fullscreen())
                    .or_else(|| self.suggested_prompt.clone())
            })
            .flatten();
        let hint_width = if mode == PromptMode::Task
            && self.fullscreen()
            && status.is_some_and(|s| !s.state.history.0.is_empty())
        {
            line_width.min(48)
        } else {
            line_width
        };
        let default_hint = prompt_hint(mode, hint_width);
        let hint = if let Some(hint) = override_hint {
            completion_hint = clip_with_ellipsis(hint, line_width);
            &completion_hint
        } else if let Some(suggestions) = &suggestions {
            &suggestions.text
        } else if menu_entries.is_some() {
            ""
        } else if self.suggested_prompt.is_some() {
            "Tab or → to use suggestion"
        } else if let Some((text, color)) =
            self.mode_hint(editor, mode, status, working, (line_width, height))
        {
            hint_color = color;
            completion_hint = text;
            &completion_hint
        } else {
            default_hint
        };
        let reserved_output_rows = if self.display.is_some() && height >= 8 {
            4
        } else {
            1
        };
        let panel_height = height.saturating_sub(reserved_output_rows).max(1);
        if self
            .shortcut_help
            .as_ref()
            .is_some_and(|help| help.draft != editor.text())
        {
            self.shortcut_help = None;
        }
        let help = self
            .shortcut_help
            .as_ref()
            .filter(|_| history_preview.is_none())
            .map(|help| {
                help.rows
                    .iter()
                    .flat_map(|row| wrap_hint(row, line_width))
                    .collect::<Vec<_>>()
            });
        let show_hint = panel_height >= 3
            && (!hint.is_empty() || menu_entries.is_some())
            && (help.is_none() || override_hint.is_some());
        let show_approval = panel_height >= 4
            && self.approval.as_ref().is_some_and(|approval| {
                approval.fits(line_width)
                    && (approval.uses_keyboard_choices()
                        || self
                            .mouse
                            .as_ref()
                            .is_some_and(mouse::Capture::clicks_enabled))
            });
        let mut status_rows = if panel_height < 4 {
            Vec::new()
        } else if let Some(status) = status {
            status.rows(line_width, panel_height >= 7)
        } else {
            working
                .and_then(|footer| {
                    status::working_row(line_width, footer.goal_seconds, footer.branch.as_ref())
                })
                .into_iter()
                .collect()
        };
        if panel_height >= 9
            && let Some(frame) = command
            && let Some(row) = status::metrics_row(line_width, &frame.input, working.is_some())
        {
            status_rows.push(row);
        }
        if panel_height >= 5
            && let Some(row) =
                working.and_then(|footer| status::queued_row(line_width, &footer.queued))
        {
            status_rows.insert(0, row);
        }
        let top_rule = panel_height >= 3 && line_width >= 4;
        let bottom_rule = panel_height >= 6 && top_rule;
        let rules = usize::from(top_rule) + usize::from(bottom_rule);
        let footer_limit = usize::from(panel_height).saturating_sub(
            status_rows.len() + usize::from(show_hint) + usize::from(show_approval) + rules + 1,
        );
        let menu = menu_entries
            .filter(|_| show_hint)
            .map(|(entries, selected)| {
                completion::CommandMenu::new(
                    entries,
                    selected,
                    editor.text(),
                    (line_width, completion::menu_rows(height).min(footer_limit)),
                    &self.menu_keys,
                )
            });
        let menu_count = menu.as_ref().map_or(0, completion::CommandMenu::len);
        let footer_limit = footer_limit - menu_count;
        let help_count = help.as_ref().map_or(0, Vec::len).min(footer_limit);
        let custom_rows = command.map_or_else(Vec::new, |command| {
            command.rows(line_width, footer_limit - help_count)
        });
        let link_rows = status
            .and_then(|status| status.footer_links)
            .or_else(|| working.and_then(|working| working.footer_links))
            .map_or_else(Vec::new, |links| {
                status::badge_rows(
                    line_width,
                    footer_limit - help_count - custom_rows.len(),
                    links,
                )
            });
        let checklist_limit = footer_limit
            .saturating_sub(custom_rows.len() + link_rows.len() + help_count)
            .min(5);
        let checklist_rows = self
            .checklist
            .as_ref()
            .filter(|_| checklist_limit > 0 && line_width > 0)
            .map_or_else(Vec::new, |checklist| {
                status::checklist_rows(checklist, line_width, checklist_limit)
            });
        let tip = working
            .and_then(|footer| footer.tip.as_ref())
            .filter(|tip| {
                panel_height >= 7
                    && tip.text().width() <= line_width
                    && footer_limit
                        > custom_rows.len() + link_rows.len() + checklist_rows.len() + help_count
            });
        let footer_rows = status_rows.len()
            + custom_rows.len()
            + link_rows.len()
            + checklist_rows.len()
            + help_count
            + usize::from(tip.is_some())
            + menu_count
            + usize::from(show_hint)
            + usize::from(show_approval);
        let rule = "─".repeat(if top_rule { line_width } else { 0 });
        let prefix = if columns >= 4 { 2 } else { 0 };
        let width = columns.saturating_sub(prefix + 1).max(1) as usize;
        let layout = editor.layout(width);
        let band_limit = usize::from(panel_height)
            .saturating_sub(footer_rows + rules + 1)
            .min(usize::from(panel_height) / 3);
        let band = match self
            .mods
            .as_ref()
            .filter(|_| band_limit > 0 && line_width >= 4)
        {
            Some(mods) => mod_band::render(
                &mods.band(line_width, band_limit, mode == PromptMode::Working),
                line_width,
                band_limit,
                self.pictures,
                &mut self.mod_images,
            ),
            None => mod_band::Band::default(),
        };
        let reserved = footer_rows + rules + band.rows.len();
        let available = usize::from(panel_height).saturating_sub(reserved).max(1);
        let max_rows = usize::from((height / 2).max(1)).min(available);
        let show_range = layout.rows.len() > max_rows && height >= 4 && available >= 2;
        let max_rows = max_rows.min(available.saturating_sub(usize::from(show_range)).max(1));
        let frame = DraftFrame::new(editor, &layout, max_rows);
        let paused = std::mem::take(&mut self.inline_paused);
        if paused {
            queue!(self.out, MoveToColumn(0))?;
        } else {
            queue!(self.out, BeginSynchronizedUpdate)?;
        }
        let start = held.position();
        let pointer = std::mem::take(&mut self.pointer_event);
        let can_skip = pointer && !paused && self.drawn && self.size == (columns, height);
        let redraw = std::mem::take(&mut self.redraw_requested);
        if redraw {
            queue!(self.out, ResetColor)?;
        }
        let panel_rows = (reserved + frame.lines.len() + usize::from(show_range)) as u16;
        let log_rows = height.saturating_sub(panel_rows);
        let message_hover = if self.display.is_some() {
            if redraw || self.size != (columns, height) {
                self.output_rows.clear();
            }
            if redraw {
                queue!(self.out, MoveTo(0, 0), Clear(ClearType::All))?;
            }
            self.size = (columns, height);
            self.before_cursor.clear();
            let hover = self.draw_output(
                line_width.max(1),
                log_rows,
                search,
                status.filter(|s| mode == PromptMode::Task && s.teammate.is_none()),
                command.map(|frame| &frame.input),
            )?;
            self.draft_region = DraftRegion {
                top: log_rows + u16::from(top_rule) + band.rows.len() as u16,
                prefix,
                first: frame.start,
                len: frame.lines.len(),
            };
            hover
        } else {
            false
        };
        let shortcuts = if show_hint
            && mode == PromptMode::Task
            && editor.text().is_empty()
            && override_hint.is_none()
            && menu.is_none()
            && suggestions.is_none()
            && hint == default_hint
            && surface::enabled(line_width)
            && self
                .mouse
                .as_ref()
                .is_some_and(mouse::Capture::clicks_enabled)
        {
            let shortcut_space = line_width.saturating_sub(prompt_hint(mode, line_width).width());
            completion::Line::shortcuts(hint, hint.width() + shortcut_space)
        } else {
            None
        };
        let has_choices = show_hint
            && (menu_count > 0
                || shortcuts.is_some()
                || suggestions
                    .as_ref()
                    .is_some_and(completion::Line::has_choices));
        if let Some(mouse) = &mut self.mouse {
            mouse.set_hover(&mut self.out, has_choices || message_hover)?;
        }
        let panel_start = if self.display.is_some() {
            let position = held.position();
            queue!(self.out, MoveTo(0, log_rows.min(height.saturating_sub(1))))?;
            position
        } else {
            let history = redraw.then(|| {
                inline_history(working, status, (line_width.max(1), usize::from(log_rows)))
            });
            self.draw_inline(held, panel_rows, log_rows, (columns, height), history)?
        };
        self.drawn = true;
        let color = self.session_color;
        let border = self.border_color(color, mode, editor, status, working);
        write!(self.out, "{}", band.setup)?;
        for (row, row_width) in &band.rows {
            write!(self.out, "{row}{}\r\n", Clear(ClearType::UntilNewLine))?;
            self.before_cursor.push(*row_width);
        }
        let mut boxed = false;
        if top_rule {
            let heading = self.input_heading(mode, editor);
            let (badge, ink) = agent_badge(
                mode,
                status
                    .filter(|status| status.teammate.is_none())
                    .and_then(|status| status.state.history.1.as_ref()),
            );
            if let Some(space) = line_width.checked_sub(badge.width() + 5) {
                boxed = true;
                let heading = clip_with_ellipsis(&heading, space);
                let room = space - heading.width();
                let detail = match mode {
                    PromptMode::Working => working::activity().map(|(detail, seconds)| {
                        match activity_title(&detail, seconds, room) {
                            ActivityTitle::Detailed(title) | ActivityTitle::Time(title) => title,
                        }
                    }),
                    PromptMode::ContextFull | PromptMode::ContextFullWithoutCommands => {
                        Some("Context full".into())
                    }
                    PromptMode::Reply => self
                        .approval
                        .as_ref()
                        .and_then(|approval| approval.subject())
                        .filter(|_| room >= 14)
                        .map(|subject| clip_with_ellipsis(subject, room - 3)),
                    _ if menu.is_some() => Some("/ Commands".into()),
                    _ if editor.text().first() == Some(&'!') => Some("$ Shell".into()),
                    _ if self.fullscreen() => {
                        status.and_then(|status| status.state.notices.completed())
                    }
                    _ => None,
                };
                let detail = detail
                    .filter(|s| s.width() < room)
                    .map_or_else(String::new, |s| format!(" {s}"));
                let fill = room - detail.width();
                label_in_color(&mut self.out, "╭", border)?;
                label_in_color(
                    &mut self.out,
                    &format!("{heading}{}{detail} ", "─".repeat(fill)),
                    border,
                )?;
                surface::badge(&mut self.out, badge, theme::color(ink))?;
                label_in_color(&mut self.out, " ─╮", border)?;
            } else {
                label(
                    &mut self.out,
                    &clip_with_ellipsis(badge.trim(), line_width),
                    ink,
                )?;
            }
            crate::tui::frame::next_row(&mut self.out)?;
            self.before_cursor.push(line_width);
        }
        self.draw_draft_lines(
            editor,
            (&frame, &layout),
            visual.as_ref(),
            ghost.as_deref(),
            (prefix, width),
            color,
        )?;
        if bottom_rule {
            crate::tui::frame::next_row(&mut self.out)?;
            if boxed {
                label_in_color(
                    &mut self.out,
                    &format!("╰{}╯", "─".repeat(line_width - 2)),
                    border,
                )?;
            } else {
                label_in_color(&mut self.out, &rule, border)?;
            }
        }
        if show_range {
            let range = format!(
                "Rows {}–{} of {}",
                frame.start + 1,
                frame.start + frame.lines.len(),
                layout.rows.len()
            );
            crate::tui::frame::next_row(&mut self.out)?;
            label(&mut self.out, &clip(&range, line_width), Color::Grey)?;
        }
        for row in custom_rows {
            crate::tui::frame::next_row(&mut self.out)?;
            row.write(&mut self.out)?;
        }
        for row in status_rows
            .into_iter()
            .chain(link_rows)
            .chain(checklist_rows)
        {
            crate::tui::frame::next_row(&mut self.out)?;
            row.write(&mut self.out)?;
        }
        for line in help.iter().flatten().take(help_count) {
            crate::tui::frame::next_row(&mut self.out)?;
            label(
                &mut self.out,
                &clip_with_ellipsis(line, line_width),
                Color::Grey,
            )?;
        }
        if let Some(tip) = tip {
            crate::tui::frame::next_row(&mut self.out)?;
            label(
                &mut self.out,
                &clip_with_ellipsis(tip.text(), line_width),
                Color::Grey,
            )?;
        }
        let menu_top = height - 1 - u16::from(show_approval) - menu_count as u16;
        if let Some(menu) = &menu {
            let hovered = self
                .completion_pointer
                .and_then(|(_, row)| row.checked_sub(menu_top))
                .and_then(|row| menu.entry_at(usize::from(row)));
            menu.draw(&mut self.out, hovered)?;
        }
        if let Some(approval) = &mut self.approval {
            if show_approval {
                crate::tui::frame::next_row(&mut self.out)?;
                approval.paint(&mut self.out, height - 1 - u16::from(show_hint), line_width)?;
            } else {
                approval.clear();
            }
        }
        if show_hint {
            crate::tui::frame::next_row(&mut self.out)?;
            if let Some(menu) = &menu {
                label(&mut self.out, &menu.caption, Color::Grey)?;
            } else if let Some(suggestions) = suggestions.as_ref().or(shortcuts.as_ref()) {
                let hovered = self
                    .completion_pointer
                    .filter(|&(_, row)| row == height - 1)
                    .and_then(|(column, _)| suggestions.choice_at(column));
                suggestions.draw(&mut self.out, hovered)?;
            } else if surface::enabled(line_width)
                && override_hint.is_none()
                && hint.contains("  ·  ")
            {
                for (index, item) in hint.split("  ·  ").enumerate() {
                    if index > 0 {
                        label(&mut self.out, "  ·  ", Color::DarkGrey)?;
                    }
                    label(
                        &mut self.out,
                        item,
                        if index == 0 { Color::Cyan } else { hint_color },
                    )?;
                }
            } else {
                label(&mut self.out, hint, hint_color)?;
            }
        }
        queue!(self.out, Clear(ClearType::UntilNewLine))?;
        self.completion = suggestions
            .or(shortcuts)
            .filter(|_| has_choices && self.mouse.is_some());
        self.completion_menu = menu
            .filter(|_| menu_count > 0 && self.mouse.is_some())
            .map(|menu| (menu_top, menu));
        if self.completion.is_none() && self.completion_menu.is_none() {
            self.completion_pointer = None;
        }
        let below = frame.lines.len() - 1 - frame.cursor_row
            + usize::from(bottom_rule)
            + usize::from(show_range)
            + footer_rows;
        self.before_cursor.extend(
            frame.lines[..frame.cursor_row]
                .iter()
                .map(|line| usize::from(prefix) + line.width()),
        );
        self.cursor_column = usize::from(prefix) + frame.cursor_column;
        let cursor = (
            self.cursor_column as u16,
            height.saturating_sub(1 + below as u16),
        );
        if !self
            .panel
            .update(held, panel_start, cursor, can_skip && start == panel_start)?
        {
            if below > 0 {
                queue!(self.out, MoveUp(below as u16))?;
            }
            queue!(self.out, MoveToColumn(self.cursor_column as u16))?;
            execute!(self.out, EndSynchronizedUpdate)?;
        }
        if let Some(tip) = tip {
            tip.mark_shown();
        }
        Ok(layout)
    }

    fn mode_hint(
        &self,
        editor: &Editor,
        mode: PromptMode,
        status: Option<&StatusLine<'_>>,
        working: Option<&working::WorkingFooter<'_>>,
        (line_width, height): (usize, u16),
    ) -> Option<(String, Color)> {
        if let (PromptMode::Working, Some((detail, seconds))) = (mode, working::activity()) {
            let verb = working.map_or("Working", |footer| footer.verb);
            let (badge, _) = agent_badge(mode, None);
            let title_room = line_width
                .checked_sub(badge.width() + 5)
                .filter(|_| height >= FRAMED_HEIGHT)
                .map(|space| space - self.input_heading(mode, editor).width().min(space));
            let hint = match title_room {
                None => working_hint(verb, &detail, seconds, line_width),
                Some(room) => match activity_title(&detail, seconds, room) {
                    ActivityTitle::Detailed(_) => working_verb_hint(verb, line_width),
                    ActivityTitle::Time(_) => interrupt_hint(&detail, line_width),
                },
            };
            Some((hint, Color::Cyan))
        } else if matches!(mode, PromptMode::Task | PromptMode::TaskWithoutCommands)
            && status.is_some_and(|status| status.ultrathink && status.teammate.is_none())
            && ultrathink_keyword(&editor.text().iter().collect::<String>())
        {
            Some((
                clip_with_ellipsis("Ultrathink · xhigh for this prompt", line_width),
                Color::Grey,
            ))
        } else if let Some(hint) = self.edit_hint.as_deref() {
            Some((clip_with_ellipsis(hint, line_width), Color::Grey))
        } else if let Some(footer) = working.filter(|footer| footer.verb != "Working") {
            Some((working_verb_hint(footer.verb, line_width), Color::Grey))
        } else {
            self.approval.as_ref().map(|approval| {
                let typed: String = editor.text().iter().collect();
                (approval.key_hint(&typed, line_width), Color::Grey)
            })
        }
    }

    fn border_color(
        &self,
        color: Option<Color>,
        mode: PromptMode,
        editor: &Editor,
        status: Option<&StatusLine<'_>>,
        working: Option<&working::WorkingFooter<'_>>,
    ) -> Color {
        let mode_border = if self.approval.is_some() {
            Some(theme::Token::Permission)
        } else if mode != PromptMode::Reply && editor.text().first() == Some(&'!') {
            Some(theme::Token::BashBorder)
        } else {
            status
                .map(|status| status.permissions)
                .or_else(|| working.map(|working| working.permission_mode))
                .and_then(theme::permission_mode_token)
        };
        color
            .or_else(|| mode_border.and_then(theme::custom_color))
            .unwrap_or_else(|| theme::color(Color::DarkCyan))
    }

    fn input_heading(&self, mode: PromptMode, editor: &Editor) -> String {
        match (mode, editor.vim_mode()) {
            (PromptMode::Reply, _) => self
                .approval
                .as_ref()
                .and_then(|approval| approval.comment_caption())
                .map_or_else(
                    || "── Reply ".to_owned(),
                    |caption| format!("── {caption} comment "),
                ),
            (_, Some(mode)) => format!("── Input · Vim {mode} "),
            _ => "── Input ".to_owned(),
        }
    }

    fn draw_draft_lines(
        &mut self,
        editor: &Editor,
        (frame, layout): (&DraftFrame, &DraftLayout),
        visual: Option<&std::ops::Range<usize>>,
        ghost: Option<&str>,
        (prefix, width): (u16, usize),
        color: Option<Color>,
    ) -> io::Result<()> {
        for (index, line) in frame.lines.iter().enumerate() {
            if index > 0 {
                crate::tui::frame::next_row(&mut self.out)?;
            }
            if prefix > 0 {
                let marker = if index == frame.cursor_row {
                    "› "
                } else {
                    "  "
                };
                label_in_color(
                    &mut self.out,
                    marker,
                    color.unwrap_or_else(|| theme::color(Color::Blue)),
                )?;
            }
            let row = &layout.rows[frame.start + index];
            if let Some(selection) = visual
                && selection.start < row.end
                && row.start < selection.end
            {
                let start = selection.start.saturating_sub(row.start);
                let end = selection.end.min(row.end) - row.start;
                let byte = |offset| {
                    line.char_indices()
                        .nth(offset)
                        .map_or(line.len(), |(i, _)| i)
                };
                let (start, end) = (byte(start), byte(end));
                write!(self.out, "{}", &line[..start])?;
                queue!(self.out, SetAttribute(Attribute::Reverse))?;
                write!(self.out, "{}", &line[start..end])?;
                queue!(self.out, SetAttribute(Attribute::NoReverse))?;
                write!(self.out, "{}", &line[end..])?;
            } else if index == frame.cursor_row
                && let Some(ghost) = ghost
            {
                let caret = editor.cursor() - layout.rows[layout.cursor_row].start;
                let byte = line
                    .char_indices()
                    .nth(caret)
                    .map_or(line.len(), |(byte, _)| byte);
                let ghost = clip_with_ellipsis(ghost, width.saturating_sub(line.width()));
                write!(self.out, "{}", &line[..byte])?;
                if !ghost.is_empty() {
                    label(&mut self.out, &ghost, Color::Grey)?;
                }
                write!(self.out, "{}", &line[byte..])?;
            } else {
                write!(self.out, "{}", spellcheck::mark(line))?;
            }
        }
        Ok(())
    }

    fn draw_inline(
        &mut self,
        held: &HeldFrame,
        panel_rows: u16,
        log_rows: u16,
        size: (u16, u16),
        history: Option<Vec<transcript::TranscriptRow>>,
    ) -> io::Result<usize> {
        let (columns, height) = size;
        let preview = self.response_line.as_ref().map_or_else(Vec::new, |line| {
            line.visible_rows(usize::from(columns), usize::from(log_rows))
        });
        let preview_top = log_rows.saturating_sub(preview.len() as u16);
        if let Some(history) = history {
            queue!(self.out, MoveTo(0, 0), Clear(ClearType::All))?;
            let first = usize::from(log_rows).saturating_sub(history.len());
            for (i, line) in history.iter().enumerate() {
                let row = (first + i) as u16;
                if row >= preview_top {
                    break;
                }
                queue!(self.out, MoveTo(0, row))?;
                line.write(&mut self.out, &line.text)?;
            }
            queue!(self.out, MoveTo(0, preview_top), SavePosition)?;
        } else if self.drawn
            && self.size == size
            && let Some(top) = self.inline_top
            && top <= preview_top
        {
            for row in top..preview_top {
                queue!(self.out, MoveTo(0, row), Clear(ClearType::UntilNewLine))?;
            }
        } else {
            if self.drawn && self.size == size {
                queue!(self.out, RestorePosition)?;
            } else {
                self.clear(size)?;
            }
            let space =
                (panel_rows + preview.len().saturating_sub(1) as u16).min(height.saturating_sub(1));
            for _ in 0..space {
                self.out.write_all(b"\x1bD")?;
            }
            if space > 0 {
                queue!(self.out, MoveUp(space))?;
            }
            queue!(self.out, SavePosition)?;
        }
        let panel_start = held.position();
        queue!(self.out, MoveTo(0, preview_top))?;
        self.inline_top = Some(preview_top);
        self.size = size;
        self.before_cursor.clear();
        for line in preview {
            self.before_cursor.push(line.width());
            write!(self.out, "{line}")?;
            if line.width() < usize::from(columns) {
                queue!(self.out, Clear(ClearType::UntilNewLine))?;
            }
            write!(self.out, "\r\n")?;
        }
        Ok(panel_start)
    }
}

fn inline_history(
    working: Option<&working::WorkingFooter<'_>>,
    status: Option<&StatusLine<'_>>,
    size: (usize, usize),
) -> Vec<transcript::TranscriptRow> {
    let mut scroll = transcript::FullscreenScroll::default();
    let verbose = working.map_or_else(
        || status.is_some_and(|status| status.verbose),
        |footer| footer.verbose,
    );
    let teammate = working.and_then(|footer| footer.teammate).or_else(|| {
        status
            .and_then(|status| status.teammate)
            .and_then(crate::background_tasks::Job::teammate_transcript)
    });
    let live = teammate.or_else(|| working.and_then(|footer| footer.transcript));
    if let Some(transcript) = live {
        transcript
            .fullscreen_rows(size, verbose, true, &mut scroll)
            .rows
    } else if let Some(status) = status {
        transcript::Transcript::from_state(status.state)
            .with_pr_url_template(status.pr_url_template.clone())
            .with_max_prose_width(status.max_prose_width)
            .with_time_format(status.time_format.clone())
            .fullscreen_rows(size, status.verbose, true, &mut scroll)
            .rows
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{HeldFrame, PromptMode, StopReason, agent_badge};
    use std::io::{self, Write};
    use unicode_width::UnicodeWidthStr;

    #[test]
    fn agent_badge_tracks_the_current_prompt_even_after_a_failed_turn() {
        let failed = StopReason::Failed("offline".into());
        for (mode, stop, expected) in [
            (PromptMode::Task, None, "○ IDLE"),
            (PromptMode::Task, Some(&StopReason::EndTurn), "○ IDLE"),
            (
                PromptMode::TaskWithoutCommands,
                Some(&StopReason::Interrupted),
                "■ STOPPED",
            ),
            (PromptMode::Task, Some(&failed), "■ STOPPED"),
            (PromptMode::Working, Some(&failed), "▶ RUNNING"),
            (PromptMode::Reply, Some(&failed), "◇ WAITING"),
            (PromptMode::ContextFull, None, "■ STOPPED"),
        ] {
            let (badge, _) = agent_badge(mode, stop);
            assert_eq!(badge.trim(), expected);
            assert_eq!(badge.width(), 11);
        }
    }

    #[derive(Default)]
    struct Terminal {
        writes: Vec<Vec<u8>>,
        flushes: usize,
    }

    impl Write for Terminal {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes.push(bytes.to_vec());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            Ok(())
        }
    }

    #[test]
    fn held_frame_reaches_the_terminal_as_one_write_despite_inner_flushes() {
        let held = HeldFrame::default();
        let mut painter = held.clone();
        write!(painter, "\x1b[2J").unwrap();
        painter.flush().unwrap();
        write!(painter, "row one\r\nrow two").unwrap();
        painter.flush().unwrap();
        let mut terminal = Terminal::default();
        held.emit(&mut terminal).unwrap();
        assert_eq!(terminal.writes, [b"\x1b[2Jrow one\r\nrow two".to_vec()]);
        assert_eq!(terminal.flushes, 1);
        held.emit(&mut terminal).unwrap();
        assert_eq!(terminal.writes.len(), 1);
        assert_eq!(terminal.flushes, 2);
    }

    #[tokio::test]
    async fn redrawn_history_shows_the_selected_teammate_instead_of_the_lead() {
        use crate::background_tasks::{Spawn, Tasks};
        use crate::tui::status::StatusLine;
        use noa_code_core::{Block, Message, Role};

        let message = |text: &str| Message {
            role: Role::Assistant,
            blocks: vec![Block::Text(text.into())],
        };
        let tasks = Tasks::default();
        let id = crate::managed_sessions::random_session_id().unwrap();
        let output = tasks.launch_teammate(
            Spawn {
                id: id.clone(),
                description: "reviewer".into(),
                name: Some("reviewer".into()),
                agent_type: "reviewer".into(),
                ancestors: vec![],
                depth: 1,
                limit: Some(2),
                transcript: None,
                skill: None,
            },
            None,
            |job| {
                Box::pin(async move {
                    job.interrupt.until(std::future::pending::<()>()).await;
                    noa_code_core::ToolOutput::ok("Stopped.")
                })
            },
        );
        assert!(!output.is_error, "{}", output.content);
        let job = tasks.matching(&id, &[]).pop().unwrap();
        job.teammate_transcript()
            .unwrap()
            .message(&message("Teammate words"));
        let mut state = crate::sessions::ConversationState::new(None);
        state.history.0.push(message("Lead words"));
        let shown = |teammate| {
            let status = StatusLine {
                teammate,
                state: &state,
                verbose: false,
                model: "fixture",
                fast_cooldown: None,
                ultrathink: false,
                permissions: "workspace-write",
                workspace: "fixture",
                skill: None,
                usage: None,
                goal_started_at: None,
                command: None,
                branch: None,
                pr_url_template: None,
                max_prose_width: None,
                time_format: &crate::wall_clock::TimeFormat::Auto,
                footer_links: None,
            };
            super::inline_history(None, Some(&status), (60, 20))
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let lead = shown(None);
        assert!(lead.contains("Lead words") && !lead.contains("Teammate words"));
        let teammate = shown(Some(&job));
        assert!(teammate.contains("Teammate words") && !teammate.contains("Lead words"));
        tasks.stop(&job.id).unwrap();
    }
}
