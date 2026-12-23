use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::ops::Range;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::style::{Color, Print, SetBackgroundColor};
use crossterm::{execute, queue};
use unicode_width::UnicodeWidthChar;

use super::keybindings::ScrollKey;
use super::transcript::RowPosition;
use crate::settings::WheelPreferences;

pub(super) struct Capture {
    stderr: bool,
    clicks: bool,
    hover: bool,
    wheel: WheelPreferences,
    wheel_motion: Cell<WheelMotion>,
}

impl Capture {
    pub(super) fn clicks_allowed() -> bool {
        std::env::var("CLAUDE_CODE_DISABLE_MOUSE_CLICKS").as_deref() != Ok("1")
    }

    pub(super) fn start(
        out: &mut impl Write,
        stderr: bool,
        wheel: &WheelPreferences,
    ) -> io::Result<Option<Self>> {
        if std::env::var("CLAUDE_CODE_DISABLE_MOUSE").as_deref() == Ok("1") {
            return Ok(None);
        }
        let capture = Self {
            stderr,
            clicks: Self::clicks_allowed(),
            hover: false,
            wheel: wheel.clone(),
            wheel_motion: Cell::new(WheelMotion::default()),
        };
        queue!(out, Print("\x1b[?1000h\x1b[?1006h"))?;
        if capture.clicks {
            queue!(out, Print("\x1b[?1002h"))?;
        }
        Ok(Some(capture))
    }

    pub(super) fn scroll(&self, event: MouseEvent) -> Option<isize> {
        self.scroll_at_speed(event, self.wheel.lines())
    }

    pub(super) fn scroll_at_speed(&self, event: MouseEvent, speed: f64) -> Option<isize> {
        let direction = match event.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            _ => return None,
        };
        let mut motion = self.wheel_motion.get();
        let lines = motion.scroll(direction, speed, self.wheel.accelerates(), Instant::now());
        self.wheel_motion.set(motion);
        Some(lines)
    }

    pub(super) fn click(&self, event: MouseEvent) -> Option<(u16, u16)> {
        (self.clicks
            && event.kind == MouseEventKind::Down(MouseButton::Left)
            && event.modifiers == KeyModifiers::NONE)
            .then_some((event.column, event.row))
    }

    pub(super) fn clicks_enabled(&self) -> bool {
        self.clicks
    }

    pub(super) fn set_hover(&mut self, out: &mut impl Write, enabled: bool) -> io::Result<()> {
        let enabled = self.clicks && enabled;
        if self.hover != enabled {
            queue!(
                out,
                Print(if enabled {
                    "\x1b[?1003h"
                } else {
                    "\x1b[?1003l\x1b[?1002h"
                })
            )?;
            self.hover = enabled;
        }
        Ok(())
    }

    pub(super) fn hover(&self, event: MouseEvent) -> Option<(u16, u16)> {
        (self.hover && event.kind == MouseEventKind::Moved).then_some((event.column, event.row))
    }
}

#[derive(Clone, Copy, Default)]
struct WheelMotion {
    speed: f64,
    remainder: f64,
    burst: Option<(Instant, i8, u8)>,
}

impl WheelMotion {
    fn scroll(&mut self, direction: i8, lines: f64, accelerate: bool, now: Instant) -> isize {
        if self.speed != lines {
            *self = Self {
                speed: lines,
                ..Self::default()
            };
        }
        let gain = if accelerate {
            let streak = self
                .burst
                .filter(|&(previous, last_direction, _)| {
                    last_direction == direction
                        && now.duration_since(previous) <= Duration::from_millis(70)
                })
                .map_or(1, |(_, _, count)| count.saturating_add(1));
            self.burst = Some((now, direction, streak));
            match streak {
                1..=2 => 1.0,
                3..=5 => 1.5,
                6..=10 => 2.0,
                _ => 3.0,
            }
        } else {
            1.0
        };
        let distance = lines * gain * f64::from(direction) + self.remainder;
        self.remainder = distance.fract();
        distance.trunc() as isize
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let disable = Print(if self.hover {
            "\x1b[?1003l\x1b[?1002l\x1b[?1006l\x1b[?1000l"
        } else if self.clicks {
            "\x1b[?1002l\x1b[?1006l\x1b[?1000l"
        } else {
            "\x1b[?1006l\x1b[?1000l"
        });
        if self.stderr {
            let _ = execute!(io::stderr(), disable);
        } else {
            let _ = execute!(io::stdout(), disable);
        }
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Point {
    row: RowPosition,
    byte: usize,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct CellPosition {
    row: RowPosition,
    column: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SelectionRange {
    anchor: Point,
    tip: Point,
    vertical_column: Option<usize>,
}

impl SelectionRange {
    fn new(anchor: Point, tip: Point) -> Self {
        Self {
            anchor,
            tip,
            vertical_column: None,
        }
    }

    fn row_bounds(&self) -> std::ops::RangeInclusive<RowPosition> {
        self.anchor.row.min(self.tip.row)..=self.anchor.row.max(self.tip.row)
    }

    fn extend(
        &mut self,
        key: KeyCode,
        rows: &BTreeMap<RowPosition, String>,
        visible: &[RowPosition],
    ) -> Option<isize> {
        let Point { row, byte } = self.tip;
        let text = &rows[&row];
        let index = visible.binary_search(&row).ok();
        let before = index
            .and_then(|index| index.checked_sub(1))
            .map(|index| visible[index]);
        let after = index.and_then(|index| visible.get(index + 1)).copied();
        if matches!(key, KeyCode::Up | KeyCode::Down) {
            self.vertical_column.get_or_insert_with(|| {
                boundaries(text)
                    .take_while(|&(offset, _)| offset <= byte)
                    .last()
                    .map_or(0, |(_, column)| column)
            });
            let (next, delta) = if key == KeyCode::Up {
                (before, -1)
            } else {
                (after, 1)
            };
            if let Some(next) = next {
                self.move_vertical(next, rows);
                return None;
            }
            return index.map(|_| delta);
        }
        self.vertical_column = None;
        self.tip = match (key, before, after) {
            (KeyCode::Left, Some(previous), _) if byte == 0 => Point {
                row: previous,
                byte: rows[&previous].len(),
            },
            (KeyCode::Left, _, _) => Point {
                row,
                byte: boundaries(text)
                    .take_while(|&(offset, _)| offset < byte)
                    .last()
                    .map_or(0, |(offset, _)| offset),
            },
            (KeyCode::Right, _, Some(next)) if byte == text.len() => Point { row: next, byte: 0 },
            (KeyCode::Right, _, _) => Point {
                row,
                byte: boundaries(text)
                    .find(|&(offset, _)| offset > byte)
                    .map_or(text.len(), |(offset, _)| offset),
            },
            (KeyCode::Home, _, _) => Point { row, byte: 0 },
            (KeyCode::End, _, _) => Point {
                row,
                byte: text.len(),
            },
            _ => self.tip,
        };
        None
    }

    fn move_vertical(&mut self, row: RowPosition, rows: &BTreeMap<RowPosition, String>) {
        let column = self
            .vertical_column
            .expect("vertical move has a display column");
        self.tip = Point {
            row,
            byte: glyph_at(&rows[&row], column).start,
        };
    }
}

struct Press {
    cell: CellPosition,
    span: Range<Point>,
    clicks: u8,
    dragged: bool,
}

struct Click {
    cell: CellPosition,
    at: Instant,
    count: u8,
}

#[derive(Default)]
pub(super) struct Selection {
    top: u16,
    width: usize,
    visible: Vec<RowPosition>,
    rows: BTreeMap<RowPosition, String>,
    range: Option<SelectionRange>,
    press: Option<Press>,
    last_click: Option<Click>,
    pending_shift: Option<isize>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum SelectionKey {
    Ignored,
    Handled,
    Scroll(isize),
}

impl Selection {
    pub(super) fn frame<'a>(
        &mut self,
        top: u16,
        width: usize,
        rows: impl Iterator<Item = (RowPosition, &'a str)>,
    ) {
        if self.width != width {
            *self = Self {
                width,
                ..Self::default()
            };
        }
        let old_first = self.visible.first().copied();
        self.visible.clear();
        for (position, text) in rows {
            let text = plain_row(text);
            if self
                .rows
                .get(&position)
                .is_some_and(|old| old != text.as_ref())
            {
                if self
                    .range
                    .as_ref()
                    .is_some_and(|range| range.row_bounds().contains(&position))
                {
                    self.range = None;
                }
                if self
                    .press
                    .as_ref()
                    .is_some_and(|press| press.cell.row == position)
                {
                    self.press = None;
                }
                if self
                    .last_click
                    .as_ref()
                    .is_some_and(|click| click.cell.row == position)
                {
                    self.last_click = None;
                }
            }
            self.visible.push(position);
            self.rows.insert(position, text.into_owned());
        }
        if self.top != top || old_first != self.visible.first().copied() {
            self.last_click = None;
        }
        if self
            .press
            .as_ref()
            .is_some_and(|press| self.visible.binary_search(&press.cell.row).is_err())
        {
            self.press = None;
        }
        self.top = top;
        if let Some(delta) = self.pending_shift.take()
            && let Some(range) = &mut self.range
        {
            let tip = range.tip.row;
            let next = if delta < 0 {
                self.visible.iter().rev().find(|&&row| row < tip)
            } else {
                self.visible.iter().find(|&&row| row > tip)
            };
            if let Some(&row) = next {
                range.move_vertical(row, &self.rows);
            }
        }
        let selected = self.range.as_ref().map(SelectionRange::row_bounds);
        self.rows.retain(|position, _| {
            self.visible.binary_search(position).is_ok()
                || selected
                    .as_ref()
                    .is_some_and(|range| range.contains(position))
        });
    }

    pub(super) fn mouse(
        &mut self,
        capture: &Capture,
        event: MouseEvent,
        out: &mut impl Write,
        auto_copy: bool,
    ) -> io::Result<SelectionUpdate> {
        if !capture.clicks || event.modifiers != KeyModifiers::NONE {
            return Ok(SelectionUpdate::default());
        }
        let previous = self.range;
        let handled = self.pointer(event, Instant::now());
        if handled && auto_copy && event.kind == MouseEventKind::Up(MouseButton::Left) {
            self.copy(out)?;
        }
        Ok(SelectionUpdate {
            handled,
            changed: previous != self.range,
        })
    }

    fn pointer(&mut self, event: MouseEvent, now: Instant) -> bool {
        let row = event.row.checked_sub(self.top).map(usize::from);
        let cell = |row| CellPosition {
            row,
            column: usize::from(event.column),
        };
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.range = None;
                self.press = None;
                let previous = self.last_click.take();
                let Some(cell) = row
                    .and_then(|index| self.visible.get(index))
                    .copied()
                    .map(cell)
                else {
                    return false;
                };
                let clicks = previous
                    .filter(|click| {
                        click.cell == cell
                            && click.count < 3
                            && now.duration_since(click.at) <= Duration::from_millis(500)
                    })
                    .map_or(1, |click| click.count + 1);
                let span = self.click_span(cell, clicks);
                if clicks > 1 {
                    self.range = Some(SelectionRange::new(span.start, span.end));
                }
                self.press = Some(Press {
                    cell,
                    span,
                    clicks,
                    dragged: false,
                });
                true
            }
            MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left) => {
                let Some(mut press) = self.press.take() else {
                    return false;
                };
                let Some((&first, &last)) = self.visible.first().zip(self.visible.last()) else {
                    return false;
                };
                let target = match row {
                    None => CellPosition {
                        row: first,
                        column: 0,
                    },
                    Some(row) if row >= self.visible.len() => CellPosition {
                        row: last,
                        column: usize::MAX,
                    },
                    Some(row) => cell(self.visible[row]),
                };
                press.dragged |= target != press.cell;
                if press.dragged {
                    let span = self.click_span(target, press.clicks);
                    self.range = if target < press.cell {
                        Some(SelectionRange::new(press.span.end, span.start))
                    } else {
                        Some(SelectionRange::new(press.span.start, span.end))
                    };
                }
                if event.kind == MouseEventKind::Up(MouseButton::Left) {
                    if !press.dragged {
                        self.last_click = Some(Click {
                            cell: press.cell,
                            at: now,
                            count: press.clicks,
                        });
                    }
                } else {
                    self.press = Some(press);
                }
                true
            }
            _ => false,
        }
    }

    fn click_span(&self, cell: CellPosition, clicks: u8) -> Range<Point> {
        let row = cell.row;
        let text = &self.rows[&row];
        let glyph = glyph_at(text, cell.column);
        let span = match clicks {
            2 => word_at(text, glyph),
            3 => 0..text.len(),
            _ => glyph,
        };
        Point {
            row,
            byte: span.start,
        }..Point {
            row,
            byte: span.end,
        }
    }

    pub(super) fn binding(
        &mut self,
        binding: ScrollKey,
        out: &mut impl Write,
    ) -> io::Result<SelectionKey> {
        match binding {
            ScrollKey::Clear => {
                let active = self.range.take().is_some() | self.press.take().is_some();
                self.last_click = None;
                self.pending_shift = None;
                Ok(if active {
                    SelectionKey::Handled
                } else {
                    SelectionKey::Ignored
                })
            }
            ScrollKey::Copy => self.key(
                KeyEvent::new(
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                ),
                out,
                true,
            ),
            ScrollKey::Extend(code) => {
                self.key(KeyEvent::new(code, KeyModifiers::SHIFT), out, true)
            }
            _ => Ok(SelectionKey::Ignored),
        }
    }

    pub(super) fn key(
        &mut self,
        key: KeyEvent,
        out: &mut impl Write,
        navigating: bool,
    ) -> io::Result<SelectionKey> {
        self.last_click = None;
        if matches!(key.code, KeyCode::Char('c' | 'C'))
            && [
                KeyModifiers::CONTROL,
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
                KeyModifiers::SUPER,
            ]
            .contains(&key.modifiers)
        {
            return Ok(if self.copy(out)? {
                SelectionKey::Handled
            } else {
                SelectionKey::Ignored
            });
        }
        if key.modifiers == KeyModifiers::SHIFT
            && matches!(
                key.code,
                KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
            )
            && let Some(range) = &mut self.range
        {
            self.pending_shift = range.extend(key.code, &self.rows, &self.visible);
            return Ok(self
                .pending_shift
                .map_or(SelectionKey::Handled, SelectionKey::Scroll));
        }
        let modified_navigation = !key.modifiers.is_empty()
            && matches!(
                key.code,
                KeyCode::Home
                    | KeyCode::End
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
            );
        if !(navigating
            || matches!(key.code, KeyCode::Esc | KeyCode::PageUp | KeyCode::PageDown)
            || modified_navigation)
        {
            self.press = None;
            self.range = None;
            self.pending_shift = None;
        }
        Ok(SelectionKey::Ignored)
    }

    pub(super) fn highlight<'a>(
        &self,
        row: u16,
        original: &'a str,
        row_background: Option<Color>,
        fullscreen: bool,
    ) -> Cow<'a, str> {
        if let Some(&row) = row
            .checked_sub(self.top)
            .and_then(|index| self.visible.get(usize::from(index)))
            && let Some((line, span)) = self.span(row)
            && !span.is_empty()
        {
            if fullscreen
                && super::colors_enabled()
                && let Some(color) = super::theme::custom_color(super::theme::Token::SelectionBg)
            {
                return Cow::Owned(format!(
                    "{}{}{}{}{}",
                    &line[..span.start],
                    SetBackgroundColor(color),
                    &line[span.clone()],
                    SetBackgroundColor(row_background.unwrap_or(Color::Reset)),
                    &line[span.end..]
                ));
            }
            return Cow::Owned(format!(
                "{}\x1b[7m{}\x1b[27m{}",
                &line[..span.start],
                &line[span.clone()],
                &line[span.end..]
            ));
        }
        Cow::Borrowed(original)
    }

    fn span(&self, row: RowPosition) -> Option<(&str, Range<usize>)> {
        let range = self
            .range
            .as_ref()
            .filter(|range| range.anchor != range.tip)?;
        let start = range.anchor.min(range.tip);
        let end = range.anchor.max(range.tip);
        if !(start.row..=end.row).contains(&row) {
            return None;
        }
        let text = self.rows.get(&row)?;
        let first = if row == start.row { start.byte } else { 0 };
        let last = if row == end.row { end.byte } else { text.len() };
        Some((text, first..last))
    }

    fn copy(&self, out: &mut impl Write) -> io::Result<bool> {
        let Some(text) = self.selected_text() else {
            return Ok(false);
        };
        super::copy::send_to_clipboard(out, &text)?;
        out.flush()?;
        Ok(true)
    }

    fn selected_text(&self) -> Option<String> {
        let range = self
            .range
            .as_ref()
            .filter(|range| range.anchor != range.tip)?;
        let text = self
            .rows
            .range(range.row_bounds())
            .filter_map(|(&row, _)| self.span(row))
            .map(|(line, span)| &line[span])
            .collect::<Vec<_>>()
            .join("\n");
        (!text.is_empty()).then_some(text)
    }
}

#[derive(Default)]
pub(super) struct SelectionUpdate {
    pub(super) handled: bool,
    pub(super) changed: bool,
}

pub(super) fn plain_row(row: &str) -> Cow<'_, str> {
    if !row.contains('\x1b') {
        return Cow::Borrowed(row);
    }
    let mut plain = String::new();
    let mut chars = row.chars();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            plain.push(ch);
            continue;
        }
        match chars.next() {
            Some('[') => {
                chars.by_ref().find(|ch| ('@'..='~').contains(ch));
            }
            Some(']') => {
                let mut escape = false;
                for ch in chars.by_ref() {
                    if ch == '\x07' || escape && ch == '\\' {
                        break;
                    }
                    escape = ch == '\x1b';
                }
            }
            _ => {}
        }
    }
    Cow::Owned(plain)
}

fn boundaries(text: &str) -> impl Iterator<Item = (usize, usize)> {
    let mut column = 0;
    text.char_indices()
        .chain(std::iter::once((text.len(), '\0')))
        .filter_map(move |(byte, ch)| {
            let width = ch.width().unwrap_or(0);
            let boundary = (byte, column);
            column += width;
            (width != 0 || byte == text.len()).then_some(boundary)
        })
}

fn glyph_at(text: &str, column: usize) -> Range<usize> {
    let mut start = 0;
    for (byte, cell) in boundaries(text) {
        if cell > column {
            return start..byte;
        }
        start = byte;
    }
    text.len()..text.len()
}

fn word_at(text: &str, glyph: Range<usize>) -> Range<usize> {
    let Some(ch) = text[glyph.clone()].chars().next() else {
        return glyph;
    };
    let separator = |ch: char| {
        ch.is_whitespace() || matches!(ch, '\'' | '"' | '`' | '<' | '>' | '(' | ')' | '{' | '}')
    };
    if separator(ch) {
        return glyph;
    }
    let left = text[..glyph.start].rfind(separator).map_or(0, |index| {
        index
            + text[index..]
                .chars()
                .next()
                .expect("token separator")
                .len_utf8()
    });
    let right = text[glyph.end..]
        .find(separator)
        .map_or(text.len(), |offset| glyph.end + offset);
    let token = text[left..right].trim_end_matches(['.', ',', ';', ':', '!', '?']);
    if glyph.end <= left + token.len()
        && (token.contains(['/', '\\'])
            || token.rsplit_once('.').is_some_and(|(_, extension)| {
                !extension.is_empty() && extension.chars().all(|ch| ch.is_alphanumeric())
            }))
    {
        return left..left + token.len();
    }
    let word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch.width() == Some(0);
    if !word(ch) {
        return glyph;
    }
    let start = text[..glyph.start]
        .char_indices()
        .rev()
        .take_while(|&(_, ch)| word(ch))
        .last()
        .map_or(glyph.start, |(index, _)| index);
    let end = text[glyph.end..]
        .find(|ch| !word(ch))
        .map_or(text.len(), |offset| glyph.end + offset);
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_wheel_speed_accumulates_until_it_can_move_a_line() {
        let start = Instant::now();
        let mut motion = WheelMotion::default();
        let rows: Vec<_> = (0..4)
            .map(|index| motion.scroll(1, 0.25, false, start + Duration::from_millis(index)))
            .collect();
        assert_eq!(rows, [0, 0, 0, 1]);
    }

    #[test]
    fn rapid_wheel_notches_accelerate_only_when_enabled_and_reset_after_a_pause() {
        let start = Instant::now();
        for (accelerate, expected) in [(true, [4, 4, 6, 4, -4]), (false, [4, 4, 4, 4, -4])] {
            let mut motion = WheelMotion::default();
            let rows =
                [(0, 1), (25, 1), (50, 1), (500, 1), (520, -1)].map(|(elapsed, direction)| {
                    motion.scroll(
                        direction,
                        4.0,
                        accelerate,
                        start + Duration::from_millis(elapsed),
                    )
                });
            assert_eq!(rows, expected);
        }
    }

    fn frame(selection: &mut Selection, top: u16, start: usize, rows: &[&str]) {
        selection.frame(
            top,
            80,
            rows.iter()
                .enumerate()
                .map(|(index, &text)| (RowPosition::line(start + index), text)),
        );
    }

    fn point(row: usize, byte: usize) -> Point {
        Point {
            row: RowPosition::line(row),
            byte,
        }
    }

    #[test]
    fn a_reverse_drag_copies_visible_text_across_linked_rows_during_unrelated_updates() {
        let mut selection = Selection::default();
        let rows = [
            "a\x1b]8;;https://example.com\x1b\\界\x1b]8;;\x1b\\",
            "be\u{301}c",
            "old",
        ];
        frame(&mut selection, 2, 0, &rows);
        selection.range = Some(SelectionRange::new(point(1, 4), point(0, 1)));
        frame(&mut selection, 2, 0, &[rows[0], rows[1], "new"]);
        assert_eq!(selection.selected_text().as_deref(), Some("界\nbe\u{301}"));
    }

    #[test]
    fn a_second_click_after_the_click_interval_does_not_select_a_word() {
        let mut selection = Selection::default();
        frame(&mut selection, 2, 0, &["first second"]);
        let now = Instant::now();
        for at in [now, now + Duration::from_millis(501)] {
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                assert!(selection.pointer(
                    MouseEvent {
                        kind,
                        column: 2,
                        row: 2,
                        modifiers: KeyModifiers::NONE
                    },
                    at
                ));
            }
        }
        assert!(selection.selected_text().is_none());
    }

    #[test]
    fn vertical_extension_restores_the_display_column_after_a_short_row() {
        let mut selection = Selection::default();
        frame(&mut selection, 1, 0, &["first", "x", "ab界cd"]);
        selection.range = Some(SelectionRange::new(point(0, 0), point(0, 4)));
        let mut output = Vec::new();
        for _ in 0..2 {
            assert_eq!(
                selection
                    .key(
                        KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT),
                        &mut output,
                        false,
                    )
                    .unwrap(),
                SelectionKey::Handled
            );
        }
        assert_eq!(
            selection.highlight(3, "ab界cd", None, true),
            "\x1b[7mab界\x1b[27mcd"
        );
        assert!(output.is_empty());
    }

    #[test]
    fn extending_past_the_bottom_keeps_text_when_the_entire_selection_is_offscreen() {
        let mut selection = Selection::default();
        frame(&mut selection, 1, 2, &["bb", "cc"]);
        selection.range = Some(SelectionRange::new(point(2, 1), point(3, 1)));
        let mut out = Vec::new();
        assert_eq!(
            selection
                .key(
                    KeyEvent::new(KeyCode::Down, KeyModifiers::SHIFT),
                    &mut out,
                    false
                )
                .unwrap(),
            SelectionKey::Scroll(1)
        );
        frame(&mut selection, 1, 3, &["cc", "dd"]);
        assert_eq!(
            selection.highlight(2, "dd", None, true),
            "\x1b[7md\x1b[27md"
        );
        frame(&mut selection, 1, 8, &["cc", "dd"]);
        assert_eq!(selection.highlight(1, "cc", None, true), "cc");
        assert_eq!(selection.selected_text().as_deref(), Some("b\ncc\nd"));
    }

    #[test]
    fn word_selection_keeps_a_url_query_but_stops_at_prose_punctuation() {
        let line = "See (https://example.com/items?id=4&full=1), then stop.";
        let url = line.find("items").unwrap();
        assert_eq!(
            &line[word_at(line, url..url + 1)],
            "https://example.com/items?id=4&full=1"
        );
        let space = line.find(' ').unwrap();
        assert_eq!(&line[word_at(line, space..space + 1)], " ");
        let prose = line.find("stop").unwrap();
        assert_eq!(&line[word_at(line, prose..prose + 1)], "stop");
    }
}
