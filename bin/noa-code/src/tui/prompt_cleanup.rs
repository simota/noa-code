use std::ops::Range;

use noa_code_tools::prompt_unicode::invisible_ranges;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cleanup {
    Unchanged,
    Send(usize),
    Review(usize),
    Empty(usize),
}

impl Cleanup {
    pub(super) fn for_text(cleaned: &str, removed: usize, slash_commands: bool) -> Self {
        let input = cleaned.trim_start();
        if input.is_empty() {
            Self::Empty(removed)
        } else if input.starts_with('!') || slash_commands && input.starts_with('/') {
            Self::Review(removed)
        } else {
            Self::Send(removed)
        }
    }

    pub(crate) fn ready(self) -> bool {
        matches!(self, Self::Unchanged | Self::Send(_))
    }

    pub(crate) fn notice(self) -> Option<String> {
        let (count, suffix) = match self {
            Self::Unchanged => return None,
            Self::Send(count) => (count, " from your prompt"),
            Self::Review(count) => (count, " · review and press Enter to send"),
            Self::Empty(count) => (count, " · nothing left to send"),
        };
        let noun = if count == 1 {
            "character"
        } else {
            "characters"
        };
        Some(format!("Removed {count} invisible {noun}{suffix}"))
    }
}

pub(super) fn without(text: &str, ranges: &[Range<usize>]) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut end = 0;
    for range in ranges {
        cleaned.push_str(&text[end..range.start]);
        end = range.end;
    }
    cleaned.push_str(&text[end..]);
    cleaned
}

pub(crate) fn clean(text: &mut String, slash_commands: bool) -> Cleanup {
    let ranges = invisible_ranges(text).collect::<Vec<_>>();
    if ranges.is_empty() {
        return Cleanup::Unchanged;
    }
    *text = without(text, &ranges);
    Cleanup::for_text(text, ranges.len(), slash_commands)
}
