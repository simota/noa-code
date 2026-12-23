use crate::READ_MAX_LINE_CHARS;

pub(crate) struct ReadPage {
    first: usize,
    last_requested: usize,
    output_bytes: usize,
    line_bytes: usize,
    whole: bool,
    allow_large: bool,
    pending: bool,
    current: String,
    current_bytes: usize,
    current_chars: usize,
    trailing_cr: bool,
    pub(crate) total_lines: usize,
    pub(crate) output: String,
    pub(crate) file_lines: Vec<String>,
    pub(crate) shortened_line: bool,
    exceeded: bool,
}

impl ReadPage {
    pub(crate) fn new(
        first: usize,
        limit: usize,
        output_bytes: usize,
        whole: bool,
        allow_large: bool,
    ) -> Self {
        let line_bytes = if allow_large {
            output_bytes
        } else {
            output_bytes.min(READ_MAX_LINE_CHARS * 4 + 1)
        };
        Self {
            first,
            last_requested: (first - 1).saturating_add(limit),
            output_bytes,
            line_bytes,
            whole,
            allow_large,
            pending: false,
            current: String::new(),
            current_bytes: 0,
            current_chars: 0,
            trailing_cr: false,
            total_lines: 0,
            output: String::new(),
            file_lines: Vec::new(),
            shortened_line: false,
            exceeded: false,
        }
    }

    pub(crate) fn push(&mut self, text: &str) {
        for part in text.split_inclusive('\n') {
            let terminated = part.ends_with('\n');
            let part = part.strip_suffix('\n').unwrap_or(part);
            self.pending = true;
            if self.wants_line(self.total_lines + 1) && !part.is_empty() {
                if self.current.len() == self.current_bytes {
                    let available = self.line_bytes - self.current.len();
                    let keep = part.floor_char_boundary(available.min(part.len()));
                    self.current.push_str(&part[..keep]);
                }
                self.current_bytes += part.len();
                self.current_chars += part.chars().count();
                self.trailing_cr = part.ends_with('\r');
            }
            if terminated {
                self.end_line(true);
            }
        }
    }

    pub(crate) fn finish(&mut self) {
        if self.pending {
            self.end_line(false);
        }
    }

    pub(crate) fn last_line(&self) -> usize {
        self.first - 1 + self.file_lines.len()
    }

    pub(crate) fn needs_input(&self) -> bool {
        !self.exceeded && self.total_lines < self.last_requested
    }

    fn wants_line(&self, number: usize) -> bool {
        !self.exceeded && (self.first..=self.last_requested).contains(&number)
    }

    fn end_line(&mut self, terminated: bool) {
        self.total_lines += 1;
        self.pending = false;
        if !self.wants_line(self.total_lines) {
            return;
        }
        let has_crlf = terminated && self.trailing_cr;
        if has_crlf && self.current.len() == self.current_bytes {
            self.current.pop();
        }
        let bytes = self.current_bytes - usize::from(has_crlf);
        let chars = self.current_chars - usize::from(has_crlf);
        let shortened = !self.allow_large && chars > READ_MAX_LINE_CHARS;
        if bytes > self.output_bytes && (!self.whole || self.allow_large || !shortened) {
            self.exceeded = true;
        } else {
            self.render_line(shortened, chars);
        }
        self.current.clear();
        self.current_bytes = 0;
        self.current_chars = 0;
        self.trailing_cr = false;
    }

    fn render_line(&mut self, shortened: bool, chars: usize) {
        let number = self.total_lines;
        let shown = if shortened {
            let Some((end, last)) = self.current.char_indices().nth(READ_MAX_LINE_CHARS - 1) else {
                self.exceeded = true;
                return;
            };
            let kept = &self.current[..end + last.len_utf8()];
            format!(
                "{kept} [line {number} has {chars} characters; this shows the first {READ_MAX_LINE_CHARS}. \
                Read more with bash, for example cut -c {}-{} on this line]",
                READ_MAX_LINE_CHARS + 1,
                READ_MAX_LINE_CHARS * 2
            )
        } else {
            self.current.clone()
        };
        let number = number.to_string();
        if number.len() + shown.len() + 2 > self.output_bytes - self.output.len() {
            self.exceeded = true;
            return;
        }
        self.output.push_str(&number);
        self.output.push('\t');
        self.output.push_str(&shown);
        self.output.push('\n');
        self.file_lines.push(shown);
        self.shortened_line |= shortened;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retaining_a_page_does_not_accumulate_outside_or_oversized_lines() {
        let mut skipped = ReadPage::new(2, 1, 100_000, false, false);
        let mut selected = ReadPage::new(1, 1, 100_000, false, false);
        let chunk = "😀".repeat(2_048);
        for _ in 0..256 {
            skipped.push(&chunk);
            selected.push(&chunk);
        }
        assert!(skipped.current.is_empty());
        assert_eq!(selected.current.len(), READ_MAX_LINE_CHARS * 4);
        skipped.push("\r\nkeep\r\n");
        skipped.finish();
        selected.finish();
        assert_eq!(skipped.total_lines, 2);
        assert_eq!(skipped.file_lines, ["keep"]);
        assert!(selected.exceeded && selected.file_lines.is_empty());
    }
}
