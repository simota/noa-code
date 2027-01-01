use super::*;

impl View {
    pub(super) fn paint(
        &self,
        lines: &[Line<'_>],
        selected: Option<usize>,
        size: (u16, u16),
        filtering: bool,
        keybindings: &Keybindings,
        (fast_hint, peek): (Option<&str>, Option<&(String, Option<jobs::PeekQuestion>)>),
    ) -> io::Result<()> {
        let (columns, height) = size;
        let width = usize::from(columns.saturating_sub(1));
        let mut out = io::stderr().lock();
        queue!(out, BeginSynchronizedUpdate, Clear(ClearType::All))?;
        write_row(
            &mut out,
            0,
            width,
            "noa-code / Background sessions",
            Color::Cyan,
        )?;
        let selected_row = selected.and_then(|index| lines[index].row());
        let preview_height = self.preview_height(height, selected_row);
        let suggestion_height = self
            .suggestions
            .as_ref()
            .map_or(0, |list| list.height(height));
        let visible = usize::from(height.saturating_sub(5 + preview_height + suggestion_height));
        let offset = selected.map_or(0, |index| (index + 1).saturating_sub(visible));
        for (index, line) in lines.iter().enumerate().skip(offset).take(visible) {
            let position = (index - offset) as u16 + 1;
            let lead = if selected == Some(index) { '›' } else { ' ' };
            let row = match line {
                Line::Header(group) => {
                    let arrow = if !filtering && self.collapsed.contains(*group) {
                        '▸'
                    } else {
                        '▾'
                    };
                    write_row(
                        &mut out,
                        position,
                        width,
                        &format!("{lead} {arrow} {}", group.title()),
                        Color::Cyan,
                    )?;
                    continue;
                }
                Line::Session(row) => row,
            };
            let (status, color) = row.state();
            let pin = if row.pinned { '*' } else { ' ' };
            let mut line = format!(
                "{lead}{pin}  {:<11} {}  ·  {}",
                status,
                row.title(),
                row.field("id")
            );
            if let Some(detail) = row.data["detail"].as_str() {
                line.push_str("  ·  ");
                line.push_str(detail);
            }
            let requests = row.activity.as_ref().map(|activity| &activity.requests);
            write_session_row(&mut out, position, width, &line, color, requests)?;
        }
        if lines.is_empty() && visible > 0 {
            write_row(
                &mut out,
                1,
                width,
                "No matching background sessions",
                Color::Grey,
            )?;
        }
        if preview_height > 0
            && let Some(row) = selected_row
            && let Some((preview, _)) = peek
        {
            paint_peek(&mut out, row, preview, (width, height, preview_height))?;
        }
        if let Some(list) = &self.suggestions {
            paint_suggestions(&mut out, list, width, height, suggestion_height)?;
        }
        let shortcuts = self.show_shortcuts.then(|| {
            let mut help = keybindings.help();
            if self.can_start_and_open
                && keybindings
                    .agent_action(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL))
                    .is_none()
            {
                help[1].insert_str(0, "Ctrl+Enter start and open · ");
            }
            help
        });
        let message = self.removal.as_ref().map_or_else(
            || {
                Cow::Borrowed(shortcuts.as_ref().map_or_else(
                    || self.input_confirmation_notice().unwrap_or(&self.message),
                    |help| {
                        if self.message == WAITING_FOR_KEY {
                            &self.message
                        } else {
                            &help[0]
                        }
                    },
                ))
            },
            |confirmation| Cow::Owned(confirmation.notice()),
        );
        if height >= 4 && !message.is_empty() {
            write_row(&mut out, height - 4, width, &message, Color::Yellow)?;
        }
        if height >= 3 {
            let (prefix, input, hint) = if let Some(rename) = &self.rename {
                ("Rename › ", &rename.input, "Enter save · Esc cancel")
            } else if self.peek {
                let hint = if self.draft.text().is_empty()
                    && peek.is_some_and(|(_, question)| question.is_some())
                {
                    "Number fills choice · Enter reply · → open · Esc close"
                } else {
                    "Enter reply · → open · ↑↓ switch · Esc close"
                };
                (self.draft_prefix(), &self.draft, hint)
            } else if self.draft.text().is_empty()
                && selected.is_some_and(|index| matches!(lines[index], Line::Header(_)))
            {
                (
                    self.draft_prefix(),
                    &self.draft,
                    "Enter expand/collapse · ? shortcuts",
                )
            } else {
                (
                    self.draft_prefix(),
                    &self.draft,
                    "↑↓ select · Enter open/start · Space peek · ? shortcuts · Esc exit",
                )
            };
            let (line, cursor_column) =
                input.displayed_line(width.saturating_sub(prefix.width()).max(1));
            write_row(
                &mut out,
                height - 3,
                width,
                &format!("{prefix}{line}"),
                Color::White,
            )?;
            let hint = if let Some(help) = &shortcuts {
                Cow::Borrowed(help[1].as_str())
            } else if suggestion_height > 0 {
                Cow::Owned(completion_keys(keybindings))
            } else if self.rename.is_none()
                && !self.peek
                && let Some(speed) = fast_hint
            {
                Cow::Owned(format!("{speed} · {hint}"))
            } else {
                Cow::Borrowed(hint)
            };
            let hint = if let Some(mode) = input.vim_mode() {
                Cow::Owned(format!("Vim {mode} · {hint}"))
            } else {
                hint
            };
            write_row(&mut out, height - 2, width, &hint, Color::Grey)?;
            if shortcuts.is_some() {
                let fixed = if keybindings
                    .agent_action(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE))
                    .is_none()
                {
                    "Alt+1–9 open in directory · Tab browse or complete"
                } else {
                    "Alt+1–9 open in directory"
                };
                let hint = format!("? or {} closes · {fixed}", keybindings.help_dismiss_hint());
                write_row(&mut out, height - 1, width, &hint, Color::Grey)?;
            }
            queue!(
                out,
                MoveTo(
                    (prefix.width() + cursor_column).min(width) as u16,
                    height - 3
                ),
                Show
            )?;
        }
        queue!(out, EndSynchronizedUpdate)?;
        out.flush()
    }
}

pub(super) fn write_session_row(
    output: &mut impl Write,
    row: u16,
    width: usize,
    text: &str,
    color: Color,
    requests: Option<&jobs::pull_requests::Requests>,
) -> io::Result<()> {
    if let Some(requests) = requests
        && let Some((first, _)) = requests.first_key_value()
        && let Some(&status) = requests.values().min()
    {
        let (caption, url) = if requests.len() == 1 {
            (first.label(), Some(first.url()))
        } else {
            let noun = if requests.keys().all(jobs::links::Request::is_merge_request) {
                "MRs"
            } else {
                "PRs"
            };
            (format!("{} {noun}", requests.len()), None)
        };
        if width > caption.width() + 2 {
            let column = width - caption.width();
            write_row(output, row, column - 2, text, color)?;
            queue!(output, MoveTo(column as u16, row))?;
            return write_request_label(output, &caption, status, url.as_deref());
        }
    }
    write_row(output, row, width, text, color)
}

pub(super) fn write_request_label(
    output: &mut impl Write,
    text: &str,
    status: PullRequestStatus,
    url: Option<&str>,
) -> io::Result<()> {
    let color = match status {
        PullRequestStatus::Ready => Color::Green,
        PullRequestStatus::Merged => Color::Magenta,
        PullRequestStatus::Draft | PullRequestStatus::Closed | PullRequestStatus::Unknown => {
            Color::Grey
        }
        _ => Color::Yellow,
    };
    if let Some(url) = url
        && !screen_reader::enabled()
        && std::env::var_os("FORCE_HYPERLINK").as_deref() != Some(OsStr::new("0"))
    {
        write!(output, "\x1b]8;;{url}\x1b\\")?;
        label(output, text, color)?;
        return write!(output, "\x1b]8;;\x1b\\");
    }
    label(output, text, color)
}

fn paint_peek(
    out: &mut io::StderrLock<'_>,
    row: &Row,
    preview: &str,
    (width, height, preview_height): (usize, u16, u16),
) -> io::Result<()> {
    let top = height - preview_height - 4;
    write_row(
        out,
        top,
        width,
        &format!("Recent output · {}", row.title()),
        Color::Cyan,
    )?;
    let requests = row
        .activity
        .as_ref()
        .into_iter()
        .flat_map(|activity| &activity.requests)
        .take(usize::from(preview_height.saturating_sub(2)))
        .collect::<Vec<_>>();
    let preview_lines = usize::from(preview_height - 1) - requests.len();
    let mut position = top + 1;
    for line in preview.lines().take(preview_lines) {
        write_row(out, position, width, line, Color::Grey)?;
        position += 1;
    }
    for (request, status) in requests {
        let url = request.url();
        let text = format!("{} · {}", request.label(), status.label());
        queue!(out, MoveTo(0, position))?;
        write_request_label(out, &clip_with_ellipsis(&text, width), *status, Some(&url))?;
        position += 1;
    }
    Ok(())
}

fn paint_suggestions(
    out: &mut io::StderrLock<'_>,
    list: &completion::Suggestions,
    width: usize,
    height: u16,
    suggestion_height: u16,
) -> io::Result<()> {
    let top = height.saturating_sub(4 + suggestion_height);
    for (index, (name, kind, selected)) in list.visible(suggestion_height).enumerate() {
        let mark = if selected { '›' } else { ' ' };
        write_row(
            out,
            top + index as u16,
            width,
            &format!(
                "{mark} {}{name}  ·  {}",
                list.query.kind.prefix(),
                kind.label()
            ),
            if selected { Color::Cyan } else { Color::Grey },
        )?;
    }
    Ok(())
}

fn completion_keys(keybindings: &Keybindings) -> String {
    [
        (AutocompleteKey::Previous, KeyCode::Up, "previous"),
        (AutocompleteKey::Next, KeyCode::Down, "next"),
        (AutocompleteKey::Accept, KeyCode::Tab, "complete"),
        (AutocompleteKey::Dismiss, KeyCode::Esc, "dismiss"),
    ]
    .into_iter()
    .filter_map(|(action, default, title)| {
        keybindings
            .completion_hint(action, default)
            .map(|key| format!("{key} {title}"))
    })
    .collect::<Vec<_>>()
    .join(" · ")
}
