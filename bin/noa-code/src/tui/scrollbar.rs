use std::io::{self, Write};
use std::ops::Range;
use std::time::{Duration, Instant};

use crossterm::cursor::MoveTo;
use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::queue;
use crossterm::style::Color;

use super::{clip_with_ellipsis, label, mouse, terminal_events as events};

const REPEAT_DELAY: Duration = Duration::from_millis(380);
const REPEAT_RATE: Duration = Duration::from_millis(70);

#[derive(Clone, Copy)]
pub(super) struct Area {
    top: u16,
    width: u16,
    slots: usize,
    count: usize,
    bar: bool,
}

impl Area {
    pub(super) fn new(top: usize, width: u16, slots: usize, count: usize, clicks: bool) -> Self {
        Self {
            top: top as u16,
            width,
            slots,
            count,
            bar: clicks && count > slots && slots >= 4 && width >= 8,
        }
    }

    pub(super) fn has_bar(self) -> bool {
        self.bar
    }

    pub(super) fn has_jumps(self) -> bool {
        self.bar && self.slots >= 6
    }

    pub(super) fn page(self) -> usize {
        self.slots - 2 * usize::from(self.has_jumps())
    }

    fn limit(self) -> usize {
        self.count.saturating_sub(self.page())
    }

    fn relative_row(self, row: u16) -> Option<usize> {
        let offset = usize::from(row.checked_sub(self.top)?);
        (offset < self.slots).then_some(offset)
    }

    fn thumb_length(self) -> usize {
        let track = self.slots - 2;
        (self.page().saturating_mul(track) / self.count).clamp(1, track - 1)
    }

    fn thumb(self, offset: usize) -> Range<usize> {
        let length = self.thumb_length();
        let travel = self.slots - 2 - length;
        let start = offset
            .saturating_mul(travel)
            .saturating_add(self.limit() / 2)
            / self.limit();
        start + 1..start + 1 + length
    }

    fn offset_at(self, track_row: usize) -> usize {
        let travel = self.slots - 2 - self.thumb_length();
        track_row
            .min(travel)
            .saturating_mul(self.limit())
            .saturating_add(travel / 2)
            / travel
    }
}

enum Hold {
    Click(u16, u16),
    Thumb {
        grab: usize,
    },
    Arrow {
        row: u16,
        step: isize,
        next: Instant,
    },
}

pub(super) enum Input {
    Event(Event),
    Redraw,
    Expired,
    Click(u16, u16),
    Choose(usize),
}

#[derive(Default)]
pub(super) struct Scroll {
    pub(super) offset: usize,
    pointer: Option<(u16, u16)>,
    hold: Option<Hold>,
}

impl Scroll {
    pub(super) fn clamp(&mut self, area: Area) {
        self.offset = self.offset.min(area.limit());
        if !area.bar && matches!(self.hold, Some(Hold::Thumb { .. } | Hold::Arrow { .. })) {
            self.hold = None;
        }
    }

    pub(super) fn reveal(&mut self, index: usize, area: Area) {
        self.clamp(area);
        self.offset = self.offset.clamp(
            (index + 1).saturating_sub(area.page()).min(area.limit()),
            index.min(area.limit()),
        );
    }

    pub(super) fn rows(&self, area: Area) -> Range<usize> {
        self.offset..(self.offset + area.page()).min(area.count)
    }

    pub(super) fn nearest(&self, index: usize, area: Area) -> usize {
        let rows = self.rows(area);
        index.clamp(rows.start, rows.end.saturating_sub(1))
    }

    pub(super) fn step(&mut self, delta: isize, area: Area) {
        self.offset = self.offset.saturating_add_signed(delta).min(area.limit());
    }

    pub(super) fn row(&self, area: Area, column: u16, row: u16) -> Option<usize> {
        if column >= area.width - u16::from(area.bar) {
            return None;
        }
        let row = area
            .relative_row(row)?
            .checked_sub(usize::from(area.has_jumps()))?;
        self.rows(area).nth(row)
    }

    pub(super) fn clear_pointer(&mut self) {
        self.pointer = None;
        self.hold = None;
    }

    fn hovered(&self, area: Area) -> bool {
        area.bar
            && (matches!(self.hold, Some(Hold::Thumb { .. } | Hold::Arrow { .. }))
                || self.pointer.is_some_and(|(column, row)| {
                    column < area.width && area.relative_row(row).is_some()
                }))
    }

    pub(super) fn paint(&self, out: &mut impl Write, area: Area) -> io::Result<()> {
        if area.has_jumps() {
            let above = self.offset;
            let below = area.count - self.rows(area).end;
            for (row, glyph, count) in [(0, '↑', above), (area.slots - 1, '↓', below)] {
                if count > 0 {
                    queue!(out, MoveTo(0, area.top + row as u16))?;
                    let hint = clip_with_ellipsis(
                        &format!("{glyph} {count} more"),
                        usize::from(area.width - 1),
                    );
                    label(out, &hint, Color::Grey)?;
                }
            }
        }
        if self.hovered(area) {
            let thumb = area.thumb(self.offset);
            for row in 0..area.slots {
                let line = match row {
                    0 => "↑",
                    row if row == area.slots - 1 => "↓",
                    row if thumb.contains(&row) => "█",
                    _ => "│",
                };
                queue!(out, MoveTo(area.width - 1, area.top + row as u16))?;
                label(out, line, Color::Grey)?;
            }
        }
        Ok(())
    }

    pub(super) fn read(
        &mut self,
        area: Area,
        capture: Option<&mouse::Capture>,
        mut read_event: impl FnMut() -> io::Result<Event>,
        deadline: Option<Instant>,
    ) -> io::Result<Input> {
        loop {
            let repeat = match self.hold {
                Some(Hold::Arrow { row, step, next }) => Some((row, step, next)),
                _ => None,
            };
            let until = deadline
                .into_iter()
                .chain(repeat.map(|(_, _, next)| next))
                .min();
            if let Some(until) = until
                && !events::poll(until.saturating_duration_since(Instant::now()))?
            {
                if Some(until) == deadline {
                    return Ok(Input::Expired);
                }
                if let Some((row, step, _)) = repeat {
                    let before = self.offset;
                    self.step(step, area);
                    self.hold = (self.offset != before).then_some(Hold::Arrow {
                        row,
                        step,
                        next: Instant::now() + REPEAT_RATE,
                    });
                }
                return Ok(Input::Redraw);
            }
            match (read_event()?, capture) {
                (Event::Mouse(event), Some(capture)) => {
                    let previous = (self.offset, self.hovered(area));
                    if let Some((column, row)) = self.mouse(event, area, capture) {
                        return Ok(self
                            .row(area, column, row)
                            .map_or(Input::Click(column, row), Input::Choose));
                    }
                    if previous != (self.offset, self.hovered(area)) {
                        return Ok(Input::Redraw);
                    }
                }
                (Event::FocusLost, _) => {
                    self.clear_pointer();
                    return Ok(Input::Redraw);
                }
                (event, _) => {
                    self.hold = None;
                    return Ok(Input::Event(event));
                }
            }
        }
    }

    pub(super) fn mouse(
        &mut self,
        event: MouseEvent,
        area: Area,
        capture: &mouse::Capture,
    ) -> Option<(u16, u16)> {
        self.pointer = Some((event.column, event.row));
        let inside = self
            .pointer
            .filter(|&(column, _)| column < area.width)
            .and_then(|(_, row)| area.relative_row(row));
        if matches!(
            event.kind,
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
        ) {
            self.hold = None;
            if inside.is_some()
                && area.limit() > 0
                && let Some(delta) = capture.scroll(event)
            {
                self.step(delta, area);
            }
            return None;
        }
        if !capture.clicks_enabled() {
            return None;
        }
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.hold = None;
                if let Some((column, row)) = capture.click(event) {
                    if let Some(relative) = inside
                        && area.bar
                        && (column == area.width - 1
                            || area.has_jumps() && (relative == 0 || relative == area.slots - 1))
                    {
                        self.press(event, area);
                    } else {
                        self.hold = Some(Hold::Click(column, row));
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => match self.hold {
                Some(Hold::Thumb { grab }) => {
                    let row =
                        usize::from(event.row).saturating_sub(usize::from(area.top) + 1 + grab);
                    self.offset = area.offset_at(row);
                }
                Some(Hold::Arrow { row, .. })
                    if event.row != row || event.column != area.width - 1 =>
                {
                    self.hold = None;
                }
                Some(Hold::Click(..)) => self.hold = None,
                _ => {}
            },
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(Hold::Click(column, row)) = self.hold.take()
                    && (column, row) == (event.column, event.row)
                    && event.modifiers == KeyModifiers::NONE
                {
                    return Some((column, row));
                }
            }
            _ => {}
        }
        None
    }

    fn press(&mut self, event: MouseEvent, area: Area) {
        let row = usize::from(event.row - area.top);
        let end = area.slots - 1;
        if event.column == area.width - 1 {
            if row == 0 || row == end {
                let step = if row == 0 { -1 } else { 1 };
                let before = self.offset;
                self.step(step, area);
                self.hold = (before != self.offset).then_some(Hold::Arrow {
                    row: event.row,
                    step,
                    next: Instant::now() + REPEAT_DELAY,
                });
            } else {
                let thumb = area.thumb(self.offset);
                if thumb.contains(&row) {
                    self.hold = Some(Hold::Thumb {
                        grab: row - thumb.start,
                    });
                } else {
                    self.offset = area.offset_at((row - 1).saturating_sub(thumb.len() / 2));
                }
            }
        } else if area.has_jumps() {
            if row == 0 {
                self.offset = 0;
            } else if row == end {
                self.offset = area.limit();
            }
        }
    }
}
