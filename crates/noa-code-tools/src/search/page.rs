use super::{GREP_MAX_CHARS, GREP_MAX_MATCHES};

pub(super) struct SearchPage {
    pub(super) content: Vec<String>,
    pub(super) total: usize,
    pub(super) bytes: usize,
    pub(super) offset: usize,
    pub(super) limit: usize,
    pub(super) max_limited: bool,
    pub(super) output_limited: bool,
}

impl SearchPage {
    pub(super) fn new(offset: usize, limit: Option<usize>) -> Self {
        let limit = limit.filter(|limit| *limit > 0);
        Self {
            content: Vec::new(),
            total: 0,
            bytes: 0,
            offset,
            limit: limit.unwrap_or(GREP_MAX_MATCHES).min(GREP_MAX_MATCHES),
            max_limited: limit.is_none_or(|limit| limit > GREP_MAX_MATCHES),
            output_limited: false,
        }
    }

    pub(super) fn wanted(&self) -> usize {
        if self.output_limited || self.content.len() >= self.limit {
            return 0;
        }
        self.offset.saturating_sub(self.total) + self.limit - self.content.len()
    }

    pub(super) fn push(&mut self, entry: impl FnOnce() -> String) -> bool {
        self.total += 1;
        if self.total <= self.offset || self.content.len() >= self.limit || self.output_limited {
            return false;
        }
        let entry = entry();
        self.bytes += entry.len() + 1;
        if self.bytes > GREP_MAX_CHARS {
            self.output_limited = true;
            return false;
        }
        self.content.push(entry);
        true
    }
}
