use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use crossterm::cursor::{Hide, MoveTo};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::Color;
use crossterm::terminal::{
    BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
};
use crossterm::{execute, queue};

use crate::side_questions::Exchange;

use super::copy::{Screen, send_to_clipboard};
use super::issue_links::Host;
use super::{
    InputMode, clip_with_ellipsis, label, prompt_size, safe_line, safe_text, terminal_events,
    transcript,
};

type Exchanges = VecDeque<(String, String)>;

pub(crate) enum Exit {
    Close,
    Fork(Exchange),
}

pub(crate) struct Panel {
    selected: usize,
    scroll: usize,
    cleared: Option<(String, String)>,
    notice: String,
    host: Option<Host>,
    screen: Option<Screen>,
    can_fork: bool,
    attached: bool,
    live: Option<(String, String)>,
    max_prose_width: Option<usize>,
}

impl Panel {
    pub(crate) fn new(
        cwd: &Path,
        len: usize,
        can_fork: bool,
        max_prose_width: Option<usize>,
    ) -> Self {
        Self {
            selected: len.saturating_sub(1),
            scroll: 0,
            cleared: None,
            notice: String::new(),
            host: Host::for_directory(cwd),
            screen: None,
            can_fork,
            attached: false,
            live: None,
            max_prose_width,
        }
    }

    pub(super) fn attached(host: Option<Host>, len: usize, max_prose_width: Option<usize>) -> Self {
        Self {
            selected: len.saturating_sub(1),
            scroll: 0,
            cleared: None,
            notice: String::new(),
            host,
            screen: None,
            can_fork: false,
            attached: true,
            live: None,
            max_prose_width,
        }
    }

    pub(super) fn set_live(&mut self, live: Option<(String, String)>, len: usize) {
        if self.live != live {
            self.selected = len.saturating_sub(1);
            self.scroll = 0;
        }
        self.live = live;
    }

    pub(super) fn attached_event(
        &mut self,
        exchanges: &mut Exchanges,
        event: Event,
        out: &mut impl Write,
    ) -> io::Result<Option<Exit>> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => match Action::key(key) {
                Some(action) => self.apply(exchanges, action, out),
                None => Ok(None),
            },
            _ => Ok(None),
        }
    }

    pub(crate) fn open(mut self, exchanges: &mut Exchanges) -> io::Result<Exit> {
        let _mode = InputMode::enter_draft(false)?;
        self.draw(exchanges)?;
        loop {
            let event = terminal_events::read()?;
            if let Some(exit) = self.handle_event(exchanges, event, &mut io::stdout().lock())? {
                return Ok(exit);
            }
        }
    }

    pub(crate) fn suspend(&mut self) {
        self.screen.take();
    }

    pub(crate) fn read(
        &mut self,
        exchanges: &mut Exchanges,
        redraw: bool,
    ) -> io::Result<Option<Exit>> {
        if redraw || self.screen.is_none() {
            self.draw(exchanges)?;
        }
        while terminal_events::poll(Duration::ZERO)? {
            let event = terminal_events::read()?;
            super::working::record_input(&event);
            if let Some(exit) = self.handle_event(exchanges, event, &mut io::stdout().lock())? {
                return Ok(Some(exit));
            }
        }
        Ok(None)
    }

    fn handle_event(
        &mut self,
        exchanges: &mut Exchanges,
        event: Event,
        out: &mut impl Write,
    ) -> io::Result<Option<Exit>> {
        let action = match event {
            Event::Resize(_, _) => Action::Resize,
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                let Some(action) = Action::key(key) else {
                    return Ok(None);
                };
                action
            }
            _ => return Ok(None),
        };
        if let Some(exit) = self.apply(exchanges, action, out)? {
            return Ok(Some(exit));
        }
        self.write_screen(exchanges, out, prompt_size())?;
        Ok(None)
    }

    fn selected<'a>(&'a self, exchanges: &'a Exchanges) -> Option<(&'a str, &'a str)> {
        self.cleared
            .as_ref()
            .or_else(|| exchanges.get(self.selected))
            .map(|(question, answer)| (question.as_str(), answer.as_str()))
    }

    fn apply(
        &mut self,
        exchanges: &mut Exchanges,
        action: Action,
        out: &mut impl Write,
    ) -> io::Result<Option<Exit>> {
        self.apply_with_copy(exchanges, action, out, send_to_clipboard)
    }

    fn apply_with_copy<W: Write>(
        &mut self,
        exchanges: &mut Exchanges,
        action: Action,
        out: &mut W,
        copy: impl FnOnce(&mut W, &str) -> io::Result<&'static str>,
    ) -> io::Result<Option<Exit>> {
        self.notice.clear();
        match action {
            Action::Close => return Ok(Some(Exit::Close)),
            Action::Scroll(delta) => self.scroll = self.scroll.saturating_add_signed(delta),
            Action::Select { delta, cycle } if !exchanges.is_empty() && self.live.is_none() => {
                let next = self.selected as isize + delta;
                self.selected = if cycle {
                    next.rem_euclid(exchanges.len() as isize) as usize
                } else {
                    next.clamp(0, exchanges.len() as isize - 1) as usize
                };
                self.scroll = 0;
            }
            Action::Copy if self.live.is_none() => {
                if let Some((_, answer)) = self.selected(exchanges) {
                    let destination = copy(out, answer)?;
                    self.notice = format!("Answer sent to {destination}.");
                }
            }
            Action::Fork if self.can_fork => {
                if let Some((question, answer)) = self.selected(exchanges) {
                    return Ok(Some(Exit::Fork(Exchange {
                        question: question.to_owned(),
                        answer: answer.to_owned(),
                    })));
                }
            }
            Action::Clear if !exchanges.is_empty() => {
                self.cleared = exchanges.get(self.selected).cloned();
                exchanges.clear();
                self.selected = 0;
                self.notice = "Side question history cleared.".into();
            }
            _ => (),
        }
        Ok(None)
    }

    fn draw(&mut self, exchanges: &Exchanges) -> io::Result<()> {
        let mut out = io::stdout().lock();
        if self.screen.is_none() {
            self.screen = Some(Screen);
            execute!(out, EnterAlternateScreen, Hide)?;
        }
        self.write_screen(exchanges, &mut out, prompt_size())
    }

    pub(super) fn write_screen(
        &mut self,
        exchanges: &Exchanges,
        out: &mut impl Write,
        (columns, height): (u16, u16),
    ) -> io::Result<()> {
        let width = usize::from(columns.saturating_sub(1).max(1));
        let (question, answer) = self
            .live
            .as_ref()
            .map(|(question, answer)| (question.as_str(), answer.as_str()))
            .or_else(|| self.selected(exchanges))
            .unwrap_or(("", ""));
        let title = clip_with_ellipsis(&format!("Side question · {}", safe_line(question)), width);
        let body = answer_rows(answer, width, self.max_prose_width, self.host.as_ref());
        let active = if self.live.is_some() {
            exchanges.len()
        } else {
            self.selected.min(exchanges.len())
        };
        let earlier = active.min(5).min(usize::from(height.saturating_sub(5)));
        let hidden = active - earlier;
        let note = hidden > 0 && height >= 5;
        let footer = usize::from(height > 1);
        let visible = usize::from(height).saturating_sub(1 + earlier + usize::from(note) + footer);
        self.scroll = self.scroll.min(body.len().saturating_sub(visible));
        queue!(
            out,
            BeginSynchronizedUpdate,
            MoveTo(0, 0),
            Hide,
            Clear(ClearType::All)
        )?;
        label(out, &title, Color::Cyan)?;
        if note {
            write!(out, "\r\n")?;
            label(
                out,
                &clip_with_ellipsis(
                    &format!(
                        "{hidden} earlier question{}",
                        if hidden == 1 { "" } else { "s" }
                    ),
                    width,
                ),
                Color::DarkGrey,
            )?;
        }
        for (question, _) in exchanges.iter().skip(hidden).take(earlier) {
            write!(out, "\r\n")?;
            label(
                out,
                &clip_with_ellipsis(&safe_line(question), width),
                Color::DarkGrey,
            )?;
        }
        for line in body.iter().skip(self.scroll).take(visible) {
            write!(out, "\r\n{line}")?;
        }
        if height > 1 {
            queue!(out, MoveTo(0, height - 1))?;
            let hint = if !self.notice.is_empty() {
                self.notice.as_str()
            } else if self.attached {
                if self.live.is_some() {
                    "← agents · Esc close"
                } else {
                    "← agents · ↑↓ scroll · Tab history · c copy · x clear · Esc close"
                }
            } else if self.can_fork {
                "↑↓ scroll · Tab history · c copy · f fork · x clear · Esc close"
            } else {
                "↑↓ scroll · Tab history · c copy · x clear · Esc close"
            };
            label(out, &clip_with_ellipsis(hint, width), Color::Grey)?;
        }
        execute!(out, EndSynchronizedUpdate)
    }
}

pub(crate) fn answer_rows(
    answer: &str,
    width: usize,
    max_prose_width: Option<usize>,
    host: Option<&Host>,
) -> Vec<String> {
    let answer = safe_text(answer);
    let links = host.map_or_else(Vec::new, |host| host.references(&answer));
    let mut rows = Vec::new();
    transcript::wrap_linked(
        &answer,
        width,
        None,
        &mut rows,
        &links,
        Some(transcript::prose_width(max_prose_width, width)),
    );
    rows.into_iter().map(|(line, _)| line).collect()
}

enum Action {
    Close,
    Scroll(isize),
    Select { delta: isize, cycle: bool },
    Copy,
    Fork,
    Clear,
    Resize,
}

impl Action {
    fn key(key: KeyEvent) -> Option<Self> {
        match (key.code, key.modifiers) {
            (KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' '), KeyModifiers::NONE)
            | (KeyCode::Char('c' | 'd'), KeyModifiers::CONTROL) => Some(Self::Close),
            (KeyCode::Up, KeyModifiers::NONE) => Some(Self::Scroll(-1)),
            (KeyCode::Down, KeyModifiers::NONE) => Some(Self::Scroll(1)),
            (KeyCode::Char('['), KeyModifiers::NONE) | (KeyCode::Left, KeyModifiers::SHIFT) => {
                Some(Self::Select {
                    delta: -1,
                    cycle: false,
                })
            }
            (KeyCode::Char(']'), KeyModifiers::NONE) | (KeyCode::Right, KeyModifiers::SHIFT) => {
                Some(Self::Select {
                    delta: 1,
                    cycle: false,
                })
            }
            (KeyCode::Tab, KeyModifiers::NONE) => Some(Self::Select {
                delta: 1,
                cycle: true,
            }),
            (KeyCode::BackTab, KeyModifiers::NONE | KeyModifiers::SHIFT)
            | (KeyCode::Tab, KeyModifiers::SHIFT) => Some(Self::Select {
                delta: -1,
                cycle: true,
            }),
            (KeyCode::Char('c'), KeyModifiers::NONE) => Some(Self::Copy),
            (KeyCode::Char('f'), KeyModifiers::NONE) => Some(Self::Fork),
            (KeyCode::Char('x'), KeyModifiers::NONE) => Some(Self::Clear),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn side_question_panel_forks_the_selected_exchange() {
        let mut exchanges = Exchanges::from([
            ("Selected question".into(), "Selected **answer**".into()),
            ("Latest question".into(), "Latest answer".into()),
        ]);
        let mut panel = panel(0);
        let key = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE);
        let action = Action::key(key).expect("fork shortcut");
        let exit = panel
            .apply(&mut exchanges, action, &mut Vec::new())
            .unwrap();
        assert!(
            matches!(exit, Some(Exit::Fork(exchange)) if exchange == Exchange {
                question: "Selected question".into(),
                answer: "Selected **answer**".into(),
            })
        );
        assert_eq!(exchanges.len(), 2);
        panel.can_fork = false;
        let action = Action::key(key).unwrap();
        assert!(
            panel
                .apply(&mut exchanges, action, &mut Vec::new())
                .unwrap()
                .is_none()
        );
    }

    fn panel(selected: usize) -> Panel {
        Panel {
            selected,
            scroll: 0,
            cleared: None,
            notice: String::new(),
            host: Host::from_remote("git@gitlab.com:team/app.git"),
            screen: None,
            can_fork: true,
            attached: false,
            live: None,
            max_prose_width: None,
        }
    }

    #[test]
    fn side_question_panel_navigates_copies_raw_text_and_clears_the_thread() {
        let mut exchanges = Exchanges::from([
            ("Old question".into(), "**old**\n".into()),
            ("New question".into(), "See team/app#12".into()),
        ]);
        let mut panel = panel(1);
        let mut out = Vec::new();
        for (key, mods) in [
            (KeyCode::Tab, KeyModifiers::NONE),
            (KeyCode::Char('c'), KeyModifiers::NONE),
        ] {
            let action = Action::key(KeyEvent::new(key, mods)).unwrap();
            assert!(
                panel
                    .apply_with_copy(&mut exchanges, action, &mut out, |out, answer| {
                        crate::tui::copy::send_osc52(out, answer)?;
                        Ok("the terminal clipboard")
                    })
                    .unwrap()
                    .is_none()
            );
        }
        assert_eq!(
            panel.selected(&exchanges),
            Some(("Old question", "**old**\n"))
        );
        assert_eq!(out, b"\x1b]52;c;KipvbGQqKgo=\x07");
        assert!(
            panel
                .apply(
                    &mut exchanges,
                    Action::key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT)).unwrap(),
                    &mut out,
                )
                .unwrap()
                .is_none()
        );
        assert!(
            panel
                .apply(&mut exchanges, Action::Clear, &mut out)
                .unwrap()
                .is_none()
        );
        assert!(exchanges.is_empty());
        assert_eq!(
            panel.selected(&exchanges),
            Some(("New question", "See team/app#12"))
        );
        assert!(matches!(
            panel
                .apply(
                    &mut exchanges,
                    Action::key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)).unwrap(),
                    &mut out,
                )
                .unwrap(),
            Some(Exit::Close)
        ));
    }

    #[test]
    fn side_question_panel_shows_recent_questions_and_scrolls_the_linked_answer() {
        let mut exchanges: Exchanges = (1..=8)
            .map(|index| (format!("Question {index}"), "Earlier answer".into()))
            .collect();
        exchanges.push_back((
            "Current".into(),
            "First line\nSecond line\nSee team/app#12.".into(),
        ));
        let mut panel = panel(8);
        let mut out = Vec::new();
        panel.write_screen(&exchanges, &mut out, (100, 10)).unwrap();
        let screen = String::from_utf8(out).unwrap();
        assert!(screen.contains("3 earlier questions"));
        assert!(screen.contains("Question 4"));
        assert!(screen.contains("Question 8"));
        assert!(!screen.contains("Question 3"));
        assert!(screen.contains("First line"));
        let mut out = Vec::new();
        let down = Action::key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)).unwrap();
        assert!(
            panel
                .apply(&mut exchanges, down, &mut out)
                .unwrap()
                .is_none()
        );
        panel.write_screen(&exchanges, &mut out, (100, 10)).unwrap();
        let screen = String::from_utf8(out).unwrap();
        assert!(!screen.contains("First line"));
        assert!(
            screen.contains("\x1b]8;;https://gitlab.com/team/app/-/issues/12\x1b\\team/app#12")
        );
    }
}
