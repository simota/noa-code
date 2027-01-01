use std::io::{self, Write};
use std::ops::Range;

use crossterm::cursor::{MoveTo, Show};
use crossterm::event::{Event, KeyCode, KeyModifiers};
use crossterm::queue;
use crossterm::style::Color;
use crossterm::terminal::{Clear, ClearType};
use unicode_width::UnicodeWidthStr;

use super::{ScreenRow, clip_with_ellipsis, label, mouse};
use crate::tui::editor::Editor;

#[derive(Default)]
pub(super) struct Search {
    query: String,
    current: Option<usize>,
    input: Option<Input>,
    forward: Option<bool>,
}

struct Input {
    draft: Editor,
    original_top: Option<usize>,
    origin: usize,
    current: Option<usize>,
    changed: bool,
}

impl Search {
    pub(super) fn open(&mut self, original_top: Option<usize>, origin: usize) {
        self.input = Some(Input {
            draft: Editor::default(),
            original_top,
            origin,
            current: None,
            changed: false,
        });
    }

    pub(super) fn editing(&self) -> bool {
        self.input.is_some()
    }

    pub(super) fn edit(&mut self, event: Event, top: &mut Option<usize>) {
        let input = self.input.as_mut().unwrap();
        let key = match event {
            Event::Key(key) => key,
            Event::Paste(text) => {
                input.draft.insert(&text.replace(['\r', '\n', '\t'], " "));
                input.changed = true;
                return;
            }
            _ => return,
        };
        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                *top = input.original_top;
                self.input = None;
            }
            (KeyCode::Enter, _) => {
                self.query = input.draft.text().iter().collect();
                self.current = input.current;
                self.input = None;
            }
            (KeyCode::Left, _) => input.draft.left(),
            (KeyCode::Right, _) => input.draft.right(),
            (KeyCode::Home, _) => input.draft.home(),
            (KeyCode::End, _) => input.draft.end(),
            (KeyCode::Backspace, _) => {
                input.draft.backspace();
                input.changed = true;
            }
            (KeyCode::Delete, _) => {
                input.draft.delete();
                input.changed = true;
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                input.draft.cut_from_line_start();
                input.changed = true;
            }
            (KeyCode::Char(ch), modifiers)
                if modifiers.difference(KeyModifiers::SHIFT).is_empty() =>
            {
                input.draft.insert(ch.encode_utf8(&mut [0; 4]));
                input.changed = true;
            }
            _ => {}
        }
    }

    pub(super) fn jump(&mut self, forward: bool) {
        self.forward = Some(forward);
    }

    pub(super) fn matches(&self) -> Option<Matches> {
        let query: String = if let Some(input) = &self.input {
            input.draft.text().iter().copied().collect()
        } else {
            self.query.clone()
        };
        (!query.is_empty()).then(|| Matches::new(&query))
    }

    pub(super) fn reveal<'a>(
        &mut self,
        matches: Option<&'a Matches>,
        top: &mut Option<usize>,
        height: usize,
    ) -> Option<&'a Range<usize>> {
        let hits = matches.map_or(&[][..], |matches| matches.hits.as_slice());
        let target = |index: usize| hits[index].start.saturating_sub(height / 3);
        if let Some(input) = &mut self.input {
            let first = hits.partition_point(|hit| hit.start < input.origin);
            input.current = (!hits.is_empty()).then(|| first % hits.len());
            if std::mem::take(&mut input.changed) {
                *top = input.current.map(target).or(input.original_top);
            }
            return input.current.and_then(|index| hits.get(index));
        }
        self.current = self.current.filter(|&index| index < hits.len());
        if let Some(forward) = self.forward.take()
            && !hits.is_empty()
        {
            let index = match (self.current, forward) {
                (Some(index), true) => (index + 1) % hits.len(),
                (Some(index), false) if index > 0 => index - 1,
                (_, true) => 0,
                (_, false) => hits.len() - 1,
            };
            self.current = Some(index);
            *top = Some(target(index));
        }
        self.current.and_then(|index| hits.get(index))
    }

    pub(super) fn draw_footer(
        &self,
        out: &mut impl Write,
        width: usize,
        height: usize,
        matches: Option<&Matches>,
    ) -> io::Result<()> {
        let count = |current: Option<usize>| match (matches, current) {
            (None, _) => String::new(),
            (Some(matches), Some(current)) => format!(" · {}/{}", current + 1, matches.hits.len()),
            (Some(matches), None) if matches.hits.is_empty() => " · No matches".into(),
            (Some(matches), None) => format!(" · {} found", matches.hits.len()),
        };
        if let Some(input) = &self.input {
            let prefix = "Find / ";
            let suffix = format!("{} · Enter accepts · Esc cancels", count(input.current));
            let available = width.saturating_sub(prefix.len() + suffix.width()).max(1);
            let layout = input.draft.layout(available);
            let visible: String = input.draft.text()[layout.rows[layout.cursor_row].clone()]
                .iter()
                .collect();
            let footer = format!("{prefix}{visible}{suffix}");
            label(out, &clip_with_ellipsis(&footer, width), Color::Cyan)?;
            queue!(
                out,
                Clear(ClearType::UntilNewLine),
                MoveTo(
                    (prefix.len() + layout.cursor_column).min(width) as u16,
                    (height - 1) as u16
                ),
                Show
            )
        } else {
            let footer = format!(
                "Ctrl+O back · / search · n/N matches{} · ? keys",
                count(self.current)
            );
            label(out, &clip_with_ellipsis(&footer, width), Color::Grey)?;
            queue!(out, Clear(ClearType::UntilNewLine))
        }
    }
}

pub(super) struct Matches {
    needle: String,
    hits: Vec<Range<usize>>,
}

impl Matches {
    fn new(query: &str) -> Self {
        Self {
            needle: query.chars().flat_map(char::to_lowercase).collect(),
            hits: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, first: usize, rows: &[ScreenRow]) {
        let rows: Vec<String> = rows
            .iter()
            .map(|(row, _)| {
                mouse::plain_row(row)
                    .chars()
                    .flat_map(char::to_lowercase)
                    .collect()
            })
            .collect();
        let trimmed: Vec<&str> = rows.iter().map(|row| row.trim()).collect();
        let mut hits = self.across(&rows.iter().map(String::as_str).collect::<Vec<_>>(), "");
        hits.extend(self.across(&trimmed, " "));
        hits.sort_unstable();
        hits.dedup();
        self.hits.extend(
            hits.into_iter()
                .map(|(from, to)| first + from..first + to + 1),
        );
    }

    fn across(&self, rows: &[&str], separator: &str) -> Vec<(usize, usize)> {
        let text = rows.join(separator);
        let mut end = 0;
        let ends: Vec<usize> = rows
            .iter()
            .map(|row| {
                end += row.len() + separator.len();
                end
            })
            .collect();
        text.match_indices(&self.needle)
            .map(|(start, found)| {
                (
                    ends.partition_point(|&end| end <= start),
                    ends.partition_point(|&end| end < start + found.len()),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_cross_a_wrap_with_or_without_the_space_it_removed() {
        let rows: Vec<ScreenRow> = [
            "Read the error",
            "message and supercali",
            "fragilistic text",
        ]
        .map(|row| (row.to_owned(), None))
        .into();
        let hits = |query: &str| {
            let mut matches = Matches::new(query);
            matches.add(10, &rows);
            matches
                .hits
                .iter()
                .map(|rows| (rows.start, rows.end))
                .collect::<Vec<_>>()
        };
        assert_eq!(hits("error message"), [(10, 12)]);
        assert_eq!(hits("califragi"), [(11, 13)]);
        assert_eq!(hits("the"), [(10, 11)]);
        assert_eq!(hits("ERROR MESSAGE AND"), [(10, 12)]);
        assert!(hits("absent").is_empty());
    }
}
