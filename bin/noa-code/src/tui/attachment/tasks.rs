use std::io::{self, Write};

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::queue;
use crossterm::style::Color;
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};

use super::{Editor, safe_text, transcript, write_row};
use crate::side_questions::attached::{Action, TaskView};
use crate::tui::edit_reply_key;

pub(super) enum Input {
    Detach,
    Navigate(Action),
    Question(String),
    Notice(&'static str),
}

pub(super) struct Panel {
    view: TaskView,
    selected: usize,
    scroll: usize,
    draft: Option<Editor>,
}

impl Panel {
    pub(super) fn new(view: TaskView) -> Self {
        Self {
            view,
            selected: 0,
            scroll: 0,
            draft: None,
        }
    }

    pub(super) fn subagent(&self) -> Option<&str> {
        match &self.view {
            TaskView::Transcript { id, .. } => Some(id),
            _ => None,
        }
    }

    pub(super) fn update(&mut self, view: TaskView) {
        match (&self.view, &view) {
            (TaskView::List(previous), TaskView::List(next)) => {
                self.selected = previous
                    .get(self.selected)
                    .and_then(|row| next.iter().position(|next| next.id == row.id))
                    .unwrap_or(self.selected.min(next.len().saturating_sub(1)));
            }
            (TaskView::Transcript { id, .. }, TaskView::Transcript { id: next, .. })
                if id == next => {}
            (TaskView::Summary(_), TaskView::Summary(_)) => {}
            _ => {
                self.scroll = 0;
                self.draft = None;
            }
        }
        self.view = view;
    }

    pub(super) fn input(&mut self, input: Event, size: (u16, u16)) -> Option<Input> {
        if let Some(draft) = &mut self.draft {
            match input {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    if key.code == KeyCode::Esc
                        || key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                    {
                        self.draft = None;
                    } else {
                        let layout = draft.layout(draft_width(size.0));
                        if matches!(edit_reply_key(draft, key, &layout), super::Action::Submit) {
                            let command = draft.take();
                            self.draft = None;
                            return Some(match crate::tui::side_question(&command) {
                                Some(question) => Input::Question(question.to_owned()),
                                None => Input::Notice("Use /btw to ask about this subagent."),
                            });
                        }
                    }
                }
                Event::Paste(text) => draft.insert_paste(&text),
                _ => {}
            }
            return None;
        }
        let Event::Key(key) = input else { return None };
        if key.kind == KeyEventKind::Release {
            return None;
        }
        match (key.code, key.modifiers) {
            (KeyCode::Left, KeyModifiers::NONE) => return Some(Input::Detach),
            (KeyCode::Esc, KeyModifiers::NONE) | (KeyCode::Char('o'), KeyModifiers::CONTROL) => {
                return Some(Input::Navigate(Action::Back));
            }
            _ => {}
        }
        match &self.view {
            TaskView::List(rows) => match (key.code, key.modifiers) {
                (KeyCode::Up, KeyModifiers::NONE) => {
                    self.selected = self.selected.saturating_sub(1)
                }
                (KeyCode::Down, KeyModifiers::NONE) => {
                    self.selected = (self.selected + 1).min(rows.len().saturating_sub(1))
                }
                (KeyCode::Enter, KeyModifiers::NONE) => {
                    return rows
                        .get(self.selected)
                        .map(|row| Input::Navigate(Action::Inspect(row.id.clone())));
                }
                (KeyCode::Char('s'), KeyModifiers::NONE) => {
                    return Some(Input::Navigate(Action::Summary));
                }
                _ => {}
            },
            TaskView::Summary(_) | TaskView::Transcript { .. } => {
                let page = usize::from(size.1.saturating_sub(3).max(1));
                match (key.code, key.modifiers) {
                    (KeyCode::Up, KeyModifiers::NONE) => {
                        self.scroll = self.scroll.saturating_add(1)
                    }
                    (KeyCode::Down, KeyModifiers::NONE) => {
                        self.scroll = self.scroll.saturating_sub(1)
                    }
                    (KeyCode::PageUp, KeyModifiers::NONE) => {
                        self.scroll = self.scroll.saturating_add(page)
                    }
                    (KeyCode::PageDown, KeyModifiers::NONE) => {
                        self.scroll = self.scroll.saturating_sub(page)
                    }
                    (KeyCode::Home, KeyModifiers::NONE) => self.scroll = usize::MAX,
                    (KeyCode::End, KeyModifiers::NONE) => self.scroll = 0,
                    (KeyCode::Char('/'), KeyModifiers::NONE) if self.subagent().is_some() => {
                        let mut draft = Editor::default();
                        draft.replace_text("/");
                        self.draft = Some(draft);
                    }
                    _ => {}
                }
            }
        }
        None
    }

    pub(super) fn paint(
        &mut self,
        out: &mut impl Write,
        notice: &str,
        size: (u16, u16),
    ) -> io::Result<()> {
        let (columns, height) = size;
        let width = usize::from(columns.saturating_sub(1)).max(1);
        let footer = if self.draft.is_some() || !notice.is_empty() {
            2
        } else {
            1
        };
        let visible = usize::from(height.saturating_sub(1 + footer));
        queue!(out, BeginSynchronizedUpdate, Hide, Clear(ClearType::All))?;
        let hint = match &self.view {
            TaskView::List(rows) => {
                write_row(out, 0, width, "Background subagents", Color::Cyan)?;
                let start = self.selected.saturating_sub(visible.saturating_sub(1));
                for (index, row) in rows.iter().enumerate().skip(start).take(visible) {
                    let selected = index == self.selected;
                    let marker = if selected { ">" } else { " " };
                    let color = if selected { Color::Cyan } else { Color::White };
                    write_row(
                        out,
                        (index - start + 1) as u16,
                        width,
                        &format!(
                            "{marker} {} · {}",
                            safe_text(&row.label),
                            safe_text(&row.status)
                        ),
                        color,
                    )?;
                }
                if rows.is_empty() && visible > 0 {
                    write_row(out, 1, width, "No subagents in this session.", Color::Grey)?;
                }
                "↑↓ select · Enter opens · s all task statuses · Esc back · ← Agents"
            }
            TaskView::Summary(text) | TaskView::Transcript { text, .. } => {
                let (label, hint) = match &self.view {
                    TaskView::Transcript { label, .. } => (
                        label.as_str(),
                        "PgUp/PgDn scroll · /btw side question · Esc tasks · ← Agents",
                    ),
                    _ => (
                        "All task statuses",
                        "PgUp/PgDn scroll · Esc tasks · ← Agents",
                    ),
                };
                write_row(out, 0, width, &safe_text(label), Color::Cyan)?;
                let mut rows = Vec::new();
                transcript::wrap(&safe_text(text), width, None, &mut rows);
                self.scroll = self.scroll.min(rows.len().saturating_sub(visible));
                let end = rows.len().saturating_sub(self.scroll);
                let start = end.saturating_sub(visible);
                for (index, (row, _)) in rows[start..end].iter().enumerate() {
                    write_row(out, index as u16 + 1, width, row, Color::White)?;
                }
                hint
            }
        };
        if height >= 2 {
            write_row(out, height - 1, width, hint, Color::Grey)?;
            if let Some(draft) = &self.draft {
                let layout = draft.layout(draft_width(columns));
                let text: String = draft.text()[layout.rows[layout.cursor_row].clone()]
                    .iter()
                    .collect();
                let row = height - 2;
                write_row(
                    out,
                    row,
                    width,
                    &format!("› {}", safe_text(&text)),
                    Color::White,
                )?;
                queue!(
                    out,
                    MoveTo((layout.cursor_column + 2).min(width) as u16, row),
                    Show
                )?;
            } else if !notice.is_empty() {
                write_row(out, height - 2, width, notice, Color::Yellow)?;
            }
        }
        queue!(out, EndSynchronizedUpdate)?;
        out.flush()
    }
}

fn draft_width(columns: u16) -> usize {
    usize::from(columns.saturating_sub(3).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::side_questions::attached::TaskRow;
    use crossterm::event::KeyEvent;

    #[test]
    fn attached_tasks_select_a_subagent_and_accept_btw_from_its_transcript() {
        let size = (100, 12);
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let mut panel = Panel::new(TaskView::List(vec![
            TaskRow {
                id: "one".into(),
                label: "First subagent".into(),
                status: "running".into(),
            },
            TaskRow {
                id: "two".into(),
                label: "Second subagent".into(),
                status: "completed".into(),
            },
        ]));
        assert!(panel.input(key(KeyCode::Down), size).is_none());
        assert!(matches!(
            panel.input(key(KeyCode::Enter), size),
            Some(Input::Navigate(Action::Inspect(id))) if id == "two"
        ));
        assert!(matches!(
            panel.input(key(KeyCode::Char('s')), size),
            Some(Input::Navigate(Action::Summary))
        ));

        panel.update(TaskView::Transcript {
            id: "two".into(),
            label: "Second subagent".into(),
            text: "Read subagent-config.toml.".into(),
        });
        assert_eq!(panel.subagent(), Some("two"));
        assert!(panel.input(key(KeyCode::Char('/')), size).is_none());
        assert!(
            panel
                .input(Event::Paste("btw What did you read?".into()), size)
                .is_none()
        );
        let control = |ch| Event::Key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL));
        assert!(panel.input(control('w'), size).is_none());
        assert!(
            panel
                .input(Event::Paste("actually ".into()), size)
                .is_none()
        );
        assert!(panel.input(control('y'), size).is_none());
        let mut screen = Vec::new();
        panel.paint(&mut screen, "", size).unwrap();
        let screen = String::from_utf8(screen).unwrap();
        assert!(screen.contains("Read subagent-config.toml."));
        assert!(screen.contains("/btw What did you actually read?"));
        assert!(matches!(
            panel.input(key(KeyCode::Enter), size),
            Some(Input::Question(question)) if question == "What did you actually read?"
        ));
        assert!(matches!(
            panel.input(key(KeyCode::Left), size),
            Some(Input::Detach)
        ));
    }
}
