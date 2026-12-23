use super::input_mode::{InputMode, prompt_size};
use super::text::{clip_with_ellipsis, label};
use super::{copy, mouse, scrollbar, terminal_events as event};
use crate::activity::{Activity, Period};
use crate::settings::WheelPreferences;
use crossterm::cursor::{Hide, MoveTo};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::Color;
use crossterm::terminal::{Clear, ClearType, EnterAlternateScreen};
use crossterm::{execute, queue};
use std::io::{self, Write};

pub(crate) fn activity_panel(activity: &Activity, session: &str) -> io::Result<()> {
    let mut panel = ReportPanel::open()?;
    let periods = Period::OPTIONS.map(|period| activity.report(period));
    let session = format!("Session usage\n{session}");
    let mut period = 0;
    let mut statistics = true;
    loop {
        let report = if statistics {
            &periods[period]
        } else {
            &session
        };
        let hint = if statistics {
            "←/→ Period · ↑/↓ Scroll · Tab Session usage · Esc Close"
        } else {
            "↑/↓ Scroll · Tab Local activity · Esc Close"
        };
        match panel.read_key(report, hint)?.map(|key| key.code) {
            None => return Ok(()),
            Some(KeyCode::Left) if statistics => {
                period = (period + periods.len() - 1) % periods.len();
                panel.reset_scroll();
            }
            Some(KeyCode::Right) if statistics => {
                period = (period + 1) % periods.len();
                panel.reset_scroll();
            }
            Some(KeyCode::Tab | KeyCode::BackTab) => {
                statistics = !statistics;
                panel.reset_scroll();
            }
            _ => {}
        }
    }
}

pub(crate) struct ReportPanel {
    pub(super) mouse: Option<mouse::Capture>,
    pub(super) _screen: copy::Screen,
    pub(super) _mode: InputMode,
    pub(super) scroll: scrollbar::Scroll,
}

impl ReportPanel {
    pub(crate) fn open() -> io::Result<Self> {
        let panel = Self {
            mouse: None,
            _mode: InputMode::enter()?,
            _screen: copy::Screen,
            scroll: Default::default(),
        };
        execute!(io::stdout(), EnterAlternateScreen, Hide)?;
        Ok(panel)
    }

    pub(super) fn open_list(wheel: &WheelPreferences) -> io::Result<Self> {
        let mut panel = Self::open()?;
        let mut out = io::stdout().lock();
        panel.mouse = mouse::Capture::start(&mut out, false, wheel)?;
        out.flush()?;
        Ok(panel)
    }

    pub(crate) fn reset_scroll(&mut self) {
        self.scroll = Default::default();
    }

    pub(crate) fn read_key(&mut self, report: &str, hint: &str) -> io::Result<Option<KeyEvent>> {
        let mut lines = report.lines();
        let title = lines.next().expect("report title");
        let lines: Vec<_> = lines.collect();
        loop {
            let (width, height) = prompt_size();
            let area = scrollbar::Area::new(
                1,
                width,
                usize::from(height.saturating_sub(2).max(1)),
                lines.len(),
                self.mouse
                    .as_ref()
                    .is_some_and(mouse::Capture::clicks_enabled),
            );
            self.scroll.clamp(area);
            let width = usize::from(width.saturating_sub(1).max(1));
            {
                let mut out = super::frame::begin()?;
                queue!(out, MoveTo(0, 0), Clear(ClearType::All))?;
                if let Some(mouse) = &mut self.mouse {
                    mouse.set_hover(&mut out, area.has_bar())?;
                }
                label(&mut out, &clip_with_ellipsis(title, width), Color::Cyan)?;
                if area.has_jumps() {
                    write!(out, "\r\n")?;
                }
                for line in &lines[self.scroll.rows(area)] {
                    write!(out, "\r\n{}", clip_with_ellipsis(line, width))?;
                }
                self.scroll.paint(&mut out, area)?;
                if height > 2 {
                    queue!(out, MoveTo(0, height - 1))?;
                    label(&mut out, &clip_with_ellipsis(hint, width), Color::Grey)?;
                }
                super::frame::present(out, io::stdout().lock())?;
            }
            let scrollbar::Input::Event(Event::Key(key)) =
                self.scroll
                    .read(area, self.mouse.as_ref(), event::read, None)?
            else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                KeyCode::Esc | KeyCode::Enter => return Ok(None),
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Ok(None);
                }
                KeyCode::Up => self.scroll.step(-1, area),
                KeyCode::Down => self.scroll.step(1, area),
                KeyCode::PageUp => self.scroll.step(-(area.page() as isize), area),
                KeyCode::PageDown => self.scroll.step(area.page() as isize, area),
                _ => return Ok(Some(key)),
            }
        }
    }
}
