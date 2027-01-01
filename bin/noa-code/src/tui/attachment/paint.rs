use super::*;

impl View {
    pub(super) fn input_prefix(&self) -> &'static str {
        match self.approval_buttons.comment_caption() {
            Some("Allow") => "Allow comment › ",
            Some("Deny") => "Deny comment › ",
            _ => PROMPT,
        }
    }

    pub(super) fn paint(
        &mut self,
        title: &str,
        header: (&str, Option<Option<u64>>),
        (question, approval_clicks): (Option<&str>, bool),
        (columns, height): (u16, u16),
    ) -> io::Result<(crate::tui::DraftLayout, bool)> {
        self.diff_region = None;
        self.previous_prompt = None;
        self.peer_disclosures.clear();
        self.link_mouse.frame(0, std::iter::empty());
        if let Some(search) = self.draft.history_search.as_ref() {
            return paint_history_search(search, (columns, height)).map(|layout| (layout, false));
        }
        let width = usize::from(columns.saturating_sub(1)).max(1);
        let show_choices = (approval_clicks || self.approval_buttons.uses_keyboard_choices())
            && height >= 5
            && self.approval_buttons.fits(width);
        if !show_choices {
            self.approval_buttons.clear();
        }
        let prefix = self.input_prefix();
        let mut out = crate::tui::frame::begin()?;
        let layout = self
            .draft
            .layout(width.saturating_sub(prefix.width()).max(1));
        self.jump_to_bottom = None;
        self.output_height = 0;
        queue!(out, Clear(ClearType::All))?;
        let mut questions = Vec::new();
        if let Some(question) = question {
            transcript::wrap(question, width, Some(Color::Yellow), &mut questions);
        }
        let question_rows = usize::from(height.saturating_sub(4) / 2).min(questions.len());
        let question_top = height.saturating_sub(4) - question_rows as u16;
        let sidebar = diff_panel::region(columns, question_top);
        self.links.preview = self.links.files && sidebar.is_some();
        self.diff_region = sidebar.filter(|_| self.diff_panel.visible());
        let output_width = self
            .diff_region
            .map_or(width, |(x, _, _)| usize::from(x - 2));
        write_row(
            &mut out,
            0,
            output_width,
            &goal_heading(title, header.0, header.1, output_width),
            Color::Cyan,
        )?;
        if height >= 5 {
            self.approval_scroll = self.approval_scroll.min(questions.len() - question_rows);
            let visible = usize::from(question_top - 1);
            let mut pinned = usize::from(self.focus.enabled() && visible > 0);
            let visible = visible - pinned;
            let navigation = visible > 1;
            self.output_height = visible - usize::from(navigation);
            let (heading, mut frame) = self.visible_output(output_width, self.output_height);
            let heading = if self.output_height > 1
                && let Some((position, title)) = frame.previous_prompt.take()
            {
                self.previous_prompt = Some((title.width(), position));
                pinned += 1;
                self.output_height -= 1;
                frame.rows.truncate(self.output_height);
                Some(TranscriptRow::new(title, Some(Color::Grey)))
            } else {
                heading
            };
            if let Some(heading) = heading.filter(|_| pinned != 0) {
                write_row(
                    &mut out,
                    1,
                    output_width,
                    &heading.text,
                    heading.foreground.unwrap_or(Color::White),
                )?;
            }
            self.selection.frame(
                (pinned + 1) as u16,
                output_width,
                frame
                    .positions
                    .iter()
                    .copied()
                    .zip(frame.rows.iter().map(|row| row.text.as_str())),
            );
            self.link_mouse.frame(
                (pinned + 1) as u16,
                frame.rows.iter().map(|row| row.links.as_slice()),
            );
            for (i, line) in frame.rows.iter().enumerate() {
                let row = (i + pinned + 1) as u16;
                if let Some(disclosure) = line.disclosure {
                    self.peer_disclosures
                        .push((row, disclosure, frame.positions[i]));
                }
                queue!(out, MoveTo(0, row))?;
                let text = self
                    .selection
                    .highlight(row, &line.text, line.background, true);
                crate::tui::styled_label(
                    &mut out,
                    &text,
                    crate::tui::theme::color(line.foreground.unwrap_or(Color::White)),
                    line.background,
                )?;
            }
            if navigation
                && let Some(label) =
                    frame.jump_label(output_width, self.chat.scroll_bottom_hint().as_deref())
            {
                let row = question_top - 1;
                self.jump_to_bottom = Some((row, label.width()));
                write_row(&mut out, row, output_width, &label, Color::Cyan)?;
            }
            if let Some((x, width, rows)) = self.diff_region {
                self.diff_panel.paint(&mut out, x, width, rows)?;
            }
            for (i, (line, _)) in questions
                .iter()
                .skip(self.approval_scroll)
                .take(question_rows)
                .enumerate()
            {
                write_row(
                    &mut out,
                    question_top + i as u16,
                    width,
                    line,
                    Color::Yellow,
                )?;
            }
            self.paint_prompt(
                &mut out,
                (width, height),
                question,
                &layout,
                prefix,
                show_choices,
            )?;
        } else {
            self.selection.frame(0, width, std::iter::empty());
        }
        crate::tui::frame::present(out, io::stderr().lock())?;
        Ok((layout, question_rows != 0))
    }

    fn paint_prompt(
        &mut self,
        out: &mut impl Write,
        (width, height): (usize, u16),
        question: Option<&str>,
        layout: &crate::tui::DraftLayout,
        prefix: &str,
        show_choices: bool,
    ) -> io::Result<()> {
        let diff_notice = self
            .diff_panel
            .asked
            .as_ref()
            .filter(|_| question.is_none())
            .map(|diff| format!("Next prompt includes the diff for {}", diff.path));
        let notice = if self.draft.exit_confirmation.deadline().is_some() {
            "Press Ctrl+D again to return to agents"
        } else if self.chat.chord.deadline.is_some() {
            WAITING_FOR_KEY
        } else if self.notice.is_empty() {
            self.focus_error
                .as_deref()
                .or(diff_notice.as_deref())
                .unwrap_or_default()
        } else {
            &self.notice
        };
        if !notice.is_empty() {
            write_row(&mut *out, height - 4, width, notice, Color::Yellow)?;
        }
        let line: String = self.draft.text()[layout.rows[layout.cursor_row].clone()]
            .iter()
            .collect();
        queue!(out, MoveTo(0, height - 3))?;
        write!(
            out,
            "{prefix}{}",
            crate::tui::clip_with_ellipsis(&safe_text(&line), width.saturating_sub(prefix.width()))
        )?;
        let mode_hint;
        if show_choices {
            queue!(out, MoveTo(0, height - 2))?;
            let mut used = self.approval_buttons.paint(&mut *out, height - 2, width)?;
            let typed: String = self.draft.text().iter().collect();
            let keys = self
                .approval_buttons
                .attached_hint(&typed, width.saturating_sub(used + 3));
            if !keys.is_empty() {
                let keys = format!(" · {keys}");
                crate::tui::label(&mut *out, &keys, Color::Grey)?;
                used += keys.width();
            }
            let hint = " · ← Agents · PgUp/PgDn review request";
            if width >= used + hint.width() {
                crate::tui::label(&mut *out, hint, Color::Grey)?;
            }
        } else {
            write_row(
                &mut *out,
                height - 2,
                width,
                if question.is_some() {
                    "← Agents · PgUp/PgDn review request"
                } else if let Some(mode) = self.draft.vim_mode() {
                    mode_hint = format!("Vim {mode} · ← Agents · Ctrl+O transcript");
                    &mode_hint
                } else {
                    "← Agents · PgUp/PgDn scroll · Ctrl+O transcript"
                },
                Color::Grey,
            )?;
        }
        if let Some(links) = &self.footer_links
            && let Some(row) = crate::tui::status::badge_rows(width, 1, links).first()
        {
            queue!(out, MoveTo(0, height - 1))?;
            row.write(&mut *out)?;
        }
        queue!(
            out,
            MoveTo(
                (prefix.width() + layout.cursor_column).min(width) as u16,
                height - 3
            ),
            Show
        )?;
        Ok(())
    }

    pub(super) fn visible_output(
        &mut self,
        width: usize,
        height: usize,
    ) -> (Option<TranscriptRow>, FullscreenRows) {
        if self.focus.enabled() {
            let mut rows = self.focus_content.as_deref().map_or_else(
                || transcript::FocusContent::default().rows(width),
                |content| content.rows_with_prose_width(width, self.max_prose_width, self.links),
            );
            let mut additional = Vec::new();
            if let Some(summary) = &self.turn_summary {
                transcript::wrap(summary, width, Some(Color::Grey), &mut additional);
            }
            if let Some((text, color)) = &self.focus_report {
                additional.push((String::new(), None));
                transcript::wrap(text, width, Some(*color), &mut additional);
            }
            rows.extend(additional.into_iter().map(TranscriptRow::from));
            let mut rows = rows.into_iter();
            let heading = rows.next();
            let rows: Vec<_> = rows.collect();
            let frame = self.scroll.render(
                height,
                !self.follow_disabled,
                self.received_messages,
                0..rows.len(),
                |row, _| vec![rows[row].clone()],
            );
            return (heading, frame);
        }
        let streaming = safe_text(&self.streaming);
        let prose_width = transcript::prose_width(self.max_prose_width, width);
        let mut streaming_layout = crate::tui::prose::Layout::new(prose_width);
        let streaming: Vec<_> = streaming_layout.lines(&streaming, width).collect();
        let lines = &self.lines;
        let first = self.first_line;
        let end = first + lines.len() + streaming.len();
        let messages = self.received_messages + usize::from(!streaming.is_empty());
        let full_peer_messages = self.full_peer_messages;
        let disclose = self.scroll.disclosure_enabled;
        let mut frame = self.scroll.render(
            height,
            !self.follow_disabled,
            messages,
            first..end,
            |index, expanded| {
                let index = index - first;
                if let Some(line) = lines.get(index) {
                    if let Some(rows) =
                        line.peer_rows(width, full_peer_messages, disclose, expanded)
                    {
                        return rows;
                    }
                    let limit = if line.prose {
                        width.min(prose_width)
                    } else {
                        width
                    };
                    TranscriptRow::display_line(
                        (line.text.as_str(), limit, limit < width),
                        line.color,
                        &line.links,
                        if line.linkify {
                            file_preview::Links {
                                preview: self.links.preview && line.preview,
                                ..self.links
                            }
                        } else {
                            file_preview::Links::default()
                        },
                    )
                } else {
                    TranscriptRow::display_line(
                        streaming[index - lines.len()],
                        Color::White,
                        &[],
                        file_preview::Links {
                            streaming: true,
                            ..self.links
                        },
                    )
                }
            },
        );
        if frame.below
            && let Some(&top) = frame.positions.first()
        {
            frame.previous_prompt = self.prompt_above(top, width);
        }
        (None, frame)
    }

    pub(super) fn prompt_above(
        &self,
        top: RowPosition,
        width: usize,
    ) -> Option<(RowPosition, String)> {
        let visible_start = top.section().checked_sub(self.first_line)?;
        if self
            .lines
            .get(visible_start)
            .is_some_and(|line| !matches!(line.prompt, PromptLine::Other))
        {
            return None;
        }
        let (offset, preview) = self
            .lines
            .iter()
            .enumerate()
            .take(visible_start)
            .rev()
            .find_map(|(offset, line)| match &line.prompt {
                PromptLine::Start(preview) => Some((offset, preview)),
                _ => None,
            })?;
        let title = transcript::previous_prompt_title(preview, width)?;
        Some((RowPosition::line(self.first_line + offset), title))
    }
}

pub(super) fn paint_history_search(
    search: &history_search::Search,
    (columns, height): (u16, u16),
) -> io::Result<crate::tui::DraftLayout> {
    let width = usize::from(columns.saturating_sub(1)).max(1);
    let (query, hint) = search.preview();
    let layout = query.layout(width.saturating_sub(PROMPT.width()).max(1));
    let query_row = height.saturating_sub(2);
    let line: String = query.text()[layout.rows[layout.cursor_row].clone()]
        .iter()
        .collect();
    let mut out = crate::tui::frame::begin()?;
    queue!(out, Clear(ClearType::All))?;
    for (row, (line, color)) in search
        .rows(width, usize::from(query_row))
        .iter()
        .enumerate()
    {
        write_row(
            &mut out,
            row as u16,
            width,
            line,
            color.unwrap_or(Color::White),
        )?;
    }
    queue!(out, MoveTo(0, query_row))?;
    write!(out, "{PROMPT}{line}")?;
    if height > 1 {
        write_row(&mut out, height - 1, width, &hint, Color::Grey)?;
    }
    queue!(
        out,
        MoveTo(
            (PROMPT.width() + layout.cursor_column).min(width) as u16,
            query_row
        ),
        Show
    )?;
    crate::tui::frame::present(out, io::stderr().lock())?;
    Ok(layout)
}
