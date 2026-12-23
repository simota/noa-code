use std::io::{self, IsTerminal};
use std::time::Instant;

use crossterm::cursor::{Hide, MoveTo};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::Color;
use crossterm::terminal::{
    BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen,
};
use crossterm::{execute, queue};
use unicode_width::UnicodeWidthStr;

use super::keybindings::{
    ChatInput, ChatKey, KeyContext, SEQUENCE_TIMED_OUT, SelectKey, TabKey, WAITING_FOR_KEY,
};
use super::{
    InputMode, clip_with_ellipsis, copy::Screen, event, label, mouse, prompt_size, safe_text,
    scrollbar,
};
use crate::settings::WheelPreferences;

struct Layout {
    size: (u16, u16),
    area: scrollbar::Area,
    tabs: Vec<String>,
}

impl Layout {
    fn tab_at(&self, column: u16, row: u16) -> Option<usize> {
        if row != 1 {
            return None;
        }
        let mut start = 0;
        self.tabs.iter().position(|label| {
            let end = start + label.width();
            let hit = (start..end).contains(&usize::from(column));
            start = end + 2;
            hit
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tab {
    RecentlyBlocked,
    Allow,
    Ask,
    Deny,
    AutoMode,
    Workspace,
}

impl Tab {
    pub(crate) const LABELS: [&'static str; 6] = [
        "Recently blocked",
        "Allow",
        "Ask",
        "Deny",
        "Auto mode",
        "Workspace",
    ];

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

pub(crate) struct Menu {
    title: &'static str,
    tabs: &'static [&'static str],
    tab: usize,
    selected: Option<usize>,
    query: String,
    searching: bool,
}

impl Menu {
    pub(crate) fn new(title: &'static str, tabs: &'static [&'static str], tab: usize) -> Self {
        Self {
            title,
            tabs,
            tab,
            selected: None,
            query: String::new(),
            searching: false,
        }
    }
    pub(crate) fn read(
        &mut self,
        subtitle: &str,
        rows: &[Vec<&str>],
        wheel: &WheelPreferences,
    ) -> io::Result<Option<(usize, usize)>> {
        let _mode = InputMode::enter()?;
        let _screen = Screen;
        let mut capture = {
            let mut out = io::stdout().lock();
            execute!(out, EnterAlternateScreen, Hide)?;
            if io::stdout().is_terminal() {
                mouse::Capture::start(&mut out, false, wheel)?
            } else {
                None
            }
        };
        let mut scroll = scrollbar::Scroll::default();
        let mut keys = ChatInput::default();
        let mut notice = keys.refresh_notice();
        loop {
            let visible = self.matches(&rows[self.tab]);
            self.selected = self.selected.filter(|&index| index < visible.len());
            let layout = self.layout(
                visible.len(),
                capture.as_ref().is_some_and(mouse::Capture::clicks_enabled),
            );
            if let Some(index) = self.selected {
                scroll.reveal(index, layout.area);
            } else {
                scroll.clamp(layout.area);
            }
            self.draw(
                subtitle,
                &visible,
                &keys,
                notice.as_deref(),
                (&layout, &scroll),
                capture.as_mut(),
            )?;
            let key = match scroll.read(
                layout.area,
                capture.as_ref(),
                event::read,
                keys.chord.deadline,
            )? {
                scrollbar::Input::Expired => {
                    if keys.chord.expire(Instant::now()) {
                        notice = Some(SEQUENCE_TIMED_OUT.to_owned());
                    }
                    continue;
                }
                scrollbar::Input::Redraw => {
                    if layout.area.page() > 0 {
                        self.selected = self
                            .selected
                            .map(|index| scroll.nearest(index, layout.area));
                    }
                    continue;
                }
                scrollbar::Input::Choose(index) => {
                    self.searching = false;
                    self.selected = Some(index);
                    return Ok(Some((self.tab, visible[index].0)));
                }
                scrollbar::Input::Click(column, row) => {
                    if let Some(tab) = layout.tab_at(column, row) {
                        self.switch_tab(tab, &mut scroll);
                    } else if row == 3 && layout.size.1 > 4 && column < layout.size.0 - 1 {
                        self.searching = true;
                        self.selected = None;
                    } else {
                        continue;
                    }
                    keys.chord.cancel();
                    notice = None;
                    continue;
                }
                scrollbar::Input::Event(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                    key
                }
                scrollbar::Input::Event(Event::Paste(text)) if self.searching => {
                    self.query.extend(
                        text.chars()
                            .map(|ch| if ch.is_control() { ' ' } else { ch }),
                    );
                    self.selected = None;
                    scroll.offset = 0;
                    continue;
                }
                _ => continue,
            };
            notice = None;
            if key.modifiers == KeyModifiers::CONTROL
                && matches!(key.code, KeyCode::Char('c' | 'd'))
            {
                return Ok(None);
            }
            if self.searching {
                let length = self.query.len();
                if self.search_key(key, scroll.offset) {
                    return Ok(None);
                }
                if self.query.len() != length {
                    scroll.offset = 0;
                }
                continue;
            }
            let (action, issue) = keys.try_accept_in(key, KeyContext::Tabs);
            notice = issue;
            match action {
                ChatKey::Tab(direction) => {
                    let len = self.tabs.len();
                    let tab = match direction {
                        TabKey::Next => (self.tab + 1) % len,
                        TabKey::Previous => (self.tab + len - 1) % len,
                    };
                    self.switch_tab(tab, &mut scroll);
                    continue;
                }
                ChatKey::Waiting => {
                    notice = Some(WAITING_FOR_KEY.to_owned());
                    continue;
                }
                ChatKey::Canceled => continue,
                _ => {}
            }
            if key.modifiers.is_empty() {
                match (key.code, self.selected) {
                    (KeyCode::Esc, _) => return Ok(None),
                    (KeyCode::Char('/'), _) => {
                        self.searching = true;
                        self.selected = None;
                        keys.chord.cancel();
                        continue;
                    }
                    (KeyCode::Down, None) if !visible.is_empty() => {
                        self.selected = Some(scroll.offset);
                        continue;
                    }
                    (KeyCode::Up, Some(0)) => {
                        self.selected = None;
                        continue;
                    }
                    _ => (),
                }
            }
            if let Some(current) = self.selected {
                let (action, issue) = keys.accept_in(key, KeyContext::Select { text_field: false });
                notice = issue.or(notice);
                match action {
                    ChatKey::Waiting => notice = Some(WAITING_FOR_KEY.to_owned()),
                    ChatKey::Select(SelectKey::Accept) => {
                        return Ok(Some((self.tab, visible[current].0)));
                    }
                    ChatKey::Select(SelectKey::Cancel) => self.selected = None,
                    ChatKey::Select(action) => {
                        self.selected = action
                            .move_selection(current, visible.len(), layout.area.page().max(1))
                            .or(self.selected);
                    }
                    _ => (),
                }
            } else {
                keys.chord.cancel();
            }
        }
    }

    fn matches<'a>(&self, rows: &[&'a str]) -> Vec<(usize, &'a str)> {
        let query = self.query.to_lowercase();
        rows.iter()
            .copied()
            .enumerate()
            .filter(|(_, row)| query.is_empty() || row.to_lowercase().contains(&query))
            .collect()
    }

    fn switch_tab(&mut self, tab: usize, scroll: &mut scrollbar::Scroll) {
        if tab != self.tab {
            self.tab = tab;
            self.selected = None;
            self.query.clear();
            self.searching = false;
            *scroll = Default::default();
        }
    }

    fn search_key(&mut self, key: KeyEvent, first_visible: usize) -> bool {
        use KeyCode::*;
        match (key.code, key.modifiers) {
            (Esc, KeyModifiers::NONE) => return true,
            (Down, KeyModifiers::NONE) => {
                self.searching = false;
                self.selected = Some(first_visible);
            }
            (Enter | Up, KeyModifiers::NONE) => self.searching = false,
            (Backspace, KeyModifiers::NONE) => {
                self.query.pop();
            }
            (Char('u'), KeyModifiers::CONTROL) => self.query.clear(),
            (Char(ch), KeyModifiers::NONE | KeyModifiers::SHIFT) if !ch.is_control() => {
                self.query.push(ch)
            }
            _ => (),
        }
        false
    }

    fn layout(&self, count: usize, clicks: bool) -> Layout {
        let size @ (width, height) = prompt_size();
        let mut tabs = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, &tab)| {
                if index == self.tab {
                    format!("[{tab}]")
                } else {
                    tab.to_owned()
                }
            })
            .collect::<Vec<_>>();
        let tab_width =
            tabs.iter().map(|tab| tab.width()).sum::<usize>() + 2 * tabs.len().saturating_sub(1);
        if height <= 2 || tab_width >= usize::from(width) {
            tabs.clear();
        }
        let slots = usize::from(height.saturating_sub(5));
        let count = if slots == 0 { 0 } else { count };
        let area = scrollbar::Area::new(4, width, slots, count, clicks);
        Layout { size, area, tabs }
    }

    fn draw(
        &self,
        subtitle: &str,
        rows: &[(usize, &str)],
        keys: &ChatInput,
        notice: Option<&str>,
        (layout, scroll): (&Layout, &scrollbar::Scroll),
        capture: Option<&mut mouse::Capture>,
    ) -> io::Result<()> {
        let (width, height) = layout.size;
        let width = usize::from(width.saturating_sub(1).max(1));
        let area = layout.area;
        let mut out = io::stdout().lock();
        queue!(
            out,
            BeginSynchronizedUpdate,
            MoveTo(0, 0),
            Clear(ClearType::All)
        )?;
        if let Some(capture) = capture {
            capture.set_hover(&mut out, area.has_bar())?;
        }
        label(
            &mut out,
            &clip_with_ellipsis(&format!("{} · {}", self.title, self.tabs[self.tab]), width),
            Color::Cyan,
        )?;
        if !layout.tabs.is_empty() {
            queue!(out, MoveTo(0, 1))?;
            label(&mut out, &layout.tabs.join("  "), Color::Grey)?;
        }
        if height > 3 {
            queue!(out, MoveTo(0, 2))?;
            label(&mut out, &clip_with_ellipsis(subtitle, width), Color::Grey)?;
        }
        if height > 4 {
            queue!(out, MoveTo(0, 3))?;
            let query = format!("Search: {}", safe_text(&self.query));
            label(
                &mut out,
                &clip_with_ellipsis(&query, width),
                if self.searching {
                    Color::Cyan
                } else {
                    Color::Grey
                },
            )?;
        }
        let first_row = 4 + u16::from(area.has_jumps());
        for (row, index) in scroll.rows(area).enumerate() {
            let text = rows[index].1;
            let selected = self.selected == Some(index);
            let mark = if selected { "›" } else { " " };
            queue!(out, MoveTo(0, first_row + row as u16))?;
            label(
                &mut out,
                &clip_with_ellipsis(&format!("{mark} {}", safe_text(text)), width),
                if selected { Color::Cyan } else { Color::White },
            )?;
        }
        if rows.is_empty() && area.page() > 0 {
            queue!(out, MoveTo(0, 4))?;
            let empty = if self.query.is_empty() {
                "No entries"
            } else {
                "No matching entries"
            };
            label(&mut out, &clip_with_ellipsis(empty, width), Color::Grey)?;
        }
        scroll.paint(&mut out, area)?;
        if height > 1 {
            let hint = notice.map_or_else(|| self.hint(keys, !rows.is_empty()), str::to_owned);
            queue!(out, MoveTo(0, height - 1))?;
            label(&mut out, &clip_with_ellipsis(&hint, width), Color::Grey)?;
        }
        execute!(out, EndSynchronizedUpdate)
    }

    fn hint(&self, keys: &ChatInput, has_rows: bool) -> String {
        if self.searching {
            return "Enter finishes search · ↓ focuses results · Esc closes".into();
        }
        let navigation = if self.selected.is_some() {
            keys.select_hint(SelectKey::Accept, KeyCode::Enter)
                .map(|key| format!("{key} opens"))
        } else {
            has_rows.then(|| "↓ focuses list".to_owned())
        };
        let tabs = [keys.tab_hint(TabKey::Previous), keys.tab_hint(TabKey::Next)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" / ");
        [
            Some("Esc closes · / searches".to_owned()),
            (!tabs.is_empty()).then(|| format!("{tabs} switch tabs")),
            navigation,
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
    }
}
