use noa_code_core::instruction_markdown::CodeFence;
use unicode_width::UnicodeWidthChar;

#[derive(Clone, Copy)]
pub(super) struct Layout {
    max: usize,
    fence: Option<(CodeFence, usize)>,
    table: Option<usize>,
    list: ListIndent,
    paragraph: bool,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct ListIndent(usize);

impl ListIndent {
    pub(super) fn content<'a>(&mut self, line: &'a str) -> (usize, &'a str) {
        let indent = indentation(line);
        let content = line.trim();
        let direct = if let Some(marker) = list_marker(content) {
            self.0 = indent + marker;
            content[marker..].trim_start()
        } else {
            if indent < self.0 && !content.is_empty() {
                self.0 = 0;
            }
            content
        };
        (indent.saturating_sub(self.0), direct)
    }
}

pub(super) enum CodeLine<'a> {
    Text,
    Open(&'a str),
    Code,
    Close,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct CodeBlocks {
    fence: Option<CodeFence>,
    list: ListIndent,
}

impl CodeBlocks {
    pub(super) fn is_open(&self) -> bool {
        self.fence.is_some()
    }

    pub(super) fn next<'a>(&mut self, line: &'a str) -> CodeLine<'a> {
        if let Some(fence) = self.fence {
            if !fence.closed_by(line.trim()) {
                return CodeLine::Code;
            }
            self.fence = None;
            return CodeLine::Close;
        }
        let (indent, content) = self.list.content(line);
        if indent <= 3
            && let Some((fence, info)) = CodeFence::open(content)
        {
            self.fence = Some(fence);
            return CodeLine::Open(info);
        }
        CodeLine::Text
    }
}

impl Layout {
    pub(super) fn new(max: usize) -> Self {
        Self {
            max,
            fence: None,
            table: None,
            list: ListIndent::default(),
            paragraph: false,
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self::new(self.max);
    }

    pub(super) fn max(&self) -> usize {
        self.max
    }

    pub(super) fn lines<'a>(
        &mut self,
        text: &'a str,
        width: usize,
    ) -> impl Iterator<Item = (&'a str, usize, bool)> {
        self.lines_before(text, None, width)
    }

    pub(super) fn lines_before<'a>(
        &mut self,
        text: &'a str,
        following: Option<&'a str>,
        width: usize,
    ) -> impl Iterator<Item = (&'a str, usize, bool)> {
        let mut lines = text.split_inclusive('\n').peekable();
        std::iter::from_fn(move || {
            let line = lines.next()?;
            let prose = self.is_prose(line, lines.peek().copied().or(following));
            let capped = prose && self.max < width;
            Some((line, if capped { self.max } else { width }, capped))
        })
    }

    pub(super) fn is_prose(&mut self, line: &str, next: Option<&str>) -> bool {
        let (quotes, line) = quoted(line);
        let content = line.trim();
        if let Some((fence, fence_quotes)) = self.fence.take()
            && quotes >= fence_quotes
        {
            if !fence.closed_by(content) {
                self.fence = Some((fence, fence_quotes));
            }
            return false;
        }
        if let Some(table) = self.table.take()
            && table == quotes
            && pipe_count(content) != 0
        {
            self.table = Some(table);
            return false;
        }
        let (relative_indent, direct) = self.list.content(line);
        if relative_indent <= 3
            && let Some((fence, _)) = CodeFence::open(direct)
        {
            self.fence = Some((fence, quotes));
            self.paragraph = false;
            return false;
        }
        if relative_indent >= 4 && !self.paragraph && !content.is_empty() {
            return false;
        }
        if pipe_count(content) != 0
            && next.is_some_and(|next| {
                let (next_quotes, next) = quoted(next);
                next_quotes == quotes && table_separator(next) == Some(table_columns(content))
            })
        {
            self.table = Some(quotes);
            self.paragraph = false;
            return false;
        }
        self.paragraph = !direct.is_empty() && !is_heading(direct);
        true
    }
}

pub(super) fn is_heading(line: &str) -> bool {
    let hashes = line.bytes().take_while(|&byte| byte == b'#').count();
    (1..=6).contains(&hashes)
        && line
            .as_bytes()
            .get(hashes)
            .is_none_or(u8::is_ascii_whitespace)
}

fn quoted(mut line: &str) -> (usize, &str) {
    let mut quotes = 0;
    loop {
        let body = line.trim_start_matches(' ');
        if line.len() - body.len() > 3 {
            return (quotes, line);
        }
        let Some(rest) = body.strip_prefix('>') else {
            return (quotes, line);
        };
        line = rest.strip_prefix(' ').unwrap_or(rest);
        quotes += 1;
    }
}

fn indentation(line: &str) -> usize {
    line.bytes()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .fold(0, |column, byte| {
            if byte == b'\t' {
                column + 4 - column % 4
            } else {
                column + 1
            }
        })
}

fn list_marker(line: &str) -> Option<usize> {
    let mut bytes = line.bytes();
    let size = match bytes.next()? {
        b'-' | b'*' | b'+' => 1,
        b'0'..=b'9' => {
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            if digits > 9 || !matches!(line.as_bytes().get(digits), Some(b'.' | b')')) {
                return None;
            }
            digits + 1
        }
        _ => return None,
    };
    line.as_bytes()
        .get(size)
        .filter(|byte| matches!(byte, b' ' | b'\t'))?;
    Some(size + 1)
}

pub(super) fn has_table_pipe(line: &str) -> bool {
    pipe_count(line) != 0
}

fn pipe_count(line: &str) -> usize {
    let mut escaped = false;
    line.bytes()
        .filter(|&byte| {
            let pipe = !escaped && byte == b'|';
            escaped = !escaped && byte == b'\\';
            pipe
        })
        .count()
}

fn table_cells(line: &str) -> &str {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let Some(without_border) = line.strip_suffix('|') else {
        return line;
    };
    let escaped = without_border
        .bytes()
        .rev()
        .take_while(|&byte| byte == b'\\')
        .count();
    if escaped.is_multiple_of(2) {
        without_border
    } else {
        line
    }
}

fn table_columns(line: &str) -> usize {
    pipe_count(table_cells(line)) + 1
}

fn table_separator(line: &str) -> Option<usize> {
    let mut columns = 0;
    for cell in table_cells(line).split('|') {
        let cell = cell.trim();
        let cell = cell.strip_prefix(':').unwrap_or(cell);
        let cell = cell.strip_suffix(':').unwrap_or(cell);
        if cell.is_empty() || !cell.bytes().all(|byte| byte == b'-') {
            return None;
        }
        columns += 1;
    }
    Some(columns)
}

pub(super) fn word_breaks(text: &str, width: usize) -> impl Iterator<Item = usize> {
    let mut start = 0;
    std::iter::from_fn(move || {
        let mut cells = 0;
        let mut space = None;
        let mut inside_word = false;
        for (offset, character) in text[start..].char_indices() {
            let size = if character == '\t' {
                8 - cells % 8
            } else {
                character.width().unwrap_or(0)
            };
            let next = start + offset;
            if cells > 0 && cells + size > width {
                start = if character.is_whitespace() {
                    next + character.len_utf8()
                } else {
                    space.unwrap_or(next)
                };
                return Some(start);
            }
            cells += size.min(width);
            if character.is_whitespace() {
                if inside_word {
                    space = Some(next + character.len_utf8());
                }
            } else {
                inside_word = true;
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenced_indented_and_table_blocks_use_the_terminal_width() {
        let source = concat!(
            "# Heading\n",
            "    indented straight after heading\n",
            "> ```rust\n",
            "> block\n",
            "> ```\n",
            "> Quoted prose\n",
            "\n",
            "    indented block\n",
            "\n",
            "One | Two\n",
            ":--- | ---:\n",
            "first | second\n",
            "\n",
            "1. Item\n",
            "    list continuation\n",
            "- ~~~text\n",
            "  list fence\n",
            "  ~~~\n",
            "Text with an ordinary | pipe.\n",
        );
        let mut layout = Layout::new(45);
        let widths = layout
            .lines(source, 100)
            .map(|(_, width, _)| width)
            .collect::<Vec<_>>();
        assert_eq!(
            widths,
            [
                45, 100, 100, 100, 100, 45, 45, 100, 45, 100, 100, 100, 45, 45, 45, 100, 100, 100,
                45
            ]
        );
    }

    #[test]
    fn word_breaks_measure_display_columns_and_split_long_words() {
        let source = "日本語 語句 alpha abcdefghijkl";
        let breaks = word_breaks(source, 8).collect::<Vec<_>>();
        let (first, rest) = source.split_at(breaks[0]);
        assert_eq!(first, "日本語 ");
        assert!(rest.starts_with("語句 alpha"));
        assert_eq!(breaks, [10, 17, 23, 31]);
    }

    #[test]
    fn word_breaks_let_a_word_end_on_the_last_column() {
        let source = "aaaa bbbb cc dd";
        let breaks = word_breaks(source, 9).collect::<Vec<_>>();
        assert_eq!(&source[..breaks[0]], "aaaa bbbb ");
        assert_eq!(breaks, [10]);
    }
}
