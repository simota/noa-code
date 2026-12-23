use std::path::Path;

use crossterm::style::Color;

pub(super) struct Grammar {
    names: &'static [&'static str],
    keywords: &'static [&'static str],
    line_comments: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
}

const C_FAMILY: &[&str] = &[
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "else",
    "enum",
    "extern",
    "false",
    "for",
    "goto",
    "if",
    "inline",
    "namespace",
    "new",
    "nullptr",
    "private",
    "protected",
    "public",
    "return",
    "sizeof",
    "static",
    "struct",
    "switch",
    "template",
    "this",
    "throw",
    "true",
    "try",
    "typedef",
    "union",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
    "int",
    "char",
    "long",
    "short",
    "unsigned",
    "signed",
    "float",
    "double",
    "bool",
    "auto",
];

const GRAMMARS: &[Grammar] = &[
    Grammar {
        names: &["rust", "rs"],
        keywords: &[
            "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
            "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
            "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super",
            "trait", "true", "type", "unsafe", "use", "where", "while",
        ],
        line_comments: &["//"],
        block_comment: Some(("/*", "*/")),
        quotes: &['"'],
    },
    Grammar {
        names: &["python", "py", "pyi"],
        keywords: &[
            "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
            "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
            "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return",
            "True", "try", "while", "with", "yield",
        ],
        line_comments: &["#"],
        block_comment: None,
        quotes: &['"', '\''],
    },
    Grammar {
        names: &[
            "javascript",
            "js",
            "jsx",
            "mjs",
            "cjs",
            "typescript",
            "ts",
            "tsx",
            "mts",
            "cts",
        ],
        keywords: &[
            "async",
            "await",
            "break",
            "case",
            "catch",
            "class",
            "const",
            "continue",
            "default",
            "delete",
            "do",
            "else",
            "export",
            "extends",
            "false",
            "finally",
            "for",
            "from",
            "function",
            "if",
            "import",
            "in",
            "instanceof",
            "interface",
            "let",
            "new",
            "null",
            "of",
            "return",
            "static",
            "super",
            "switch",
            "this",
            "throw",
            "true",
            "try",
            "type",
            "typeof",
            "undefined",
            "var",
            "void",
            "while",
            "yield",
        ],
        line_comments: &["//"],
        block_comment: Some(("/*", "*/")),
        quotes: &['"', '\'', '`'],
    },
    Grammar {
        names: &["go", "golang"],
        keywords: &[
            "break",
            "case",
            "chan",
            "const",
            "continue",
            "default",
            "defer",
            "else",
            "fallthrough",
            "false",
            "for",
            "func",
            "go",
            "goto",
            "if",
            "import",
            "interface",
            "map",
            "nil",
            "package",
            "range",
            "return",
            "select",
            "struct",
            "switch",
            "true",
            "type",
            "var",
        ],
        line_comments: &["//"],
        block_comment: Some(("/*", "*/")),
        quotes: &['"', '\'', '`'],
    },
    Grammar {
        names: &[
            "c", "h", "cpp", "c++", "cc", "cxx", "hpp", "hh", "hxx", "java", "cs", "csharp",
            "kotlin", "kt", "kts", "swift", "scala", "dart",
        ],
        keywords: C_FAMILY,
        line_comments: &["//"],
        block_comment: Some(("/*", "*/")),
        quotes: &['"', '\''],
    },
    Grammar {
        names: &["ruby", "rb"],
        keywords: &[
            "begin", "break", "case", "class", "def", "do", "else", "elsif", "end", "ensure",
            "false", "for", "if", "in", "module", "next", "nil", "not", "or", "and", "redo",
            "rescue", "retry", "return", "self", "super", "then", "true", "unless", "until",
            "when", "while", "yield",
        ],
        line_comments: &["#"],
        block_comment: None,
        quotes: &['"', '\''],
    },
    Grammar {
        names: &["sh", "bash", "zsh", "shell", "console", "fish", "ksh"],
        keywords: &[
            "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if",
            "in", "local", "return", "then", "until", "while",
        ],
        line_comments: &["#"],
        block_comment: None,
        quotes: &['"', '\''],
    },
    Grammar {
        names: &["toml", "ini", "cfg", "conf", "yaml", "yml"],
        keywords: &["true", "false", "null", "yes", "no", "on", "off"],
        line_comments: &["#"],
        block_comment: None,
        quotes: &['"', '\''],
    },
    Grammar {
        names: &["json", "jsonc", "json5", "jsonl"],
        keywords: &["true", "false", "null"],
        line_comments: &[],
        block_comment: None,
        quotes: &['"'],
    },
    Grammar {
        names: &["sql", "psql", "mysql", "sqlite"],
        keywords: &[
            "select", "from", "where", "insert", "into", "values", "update", "set", "delete",
            "create", "table", "drop", "alter", "join", "left", "right", "inner", "outer", "on",
            "group", "by", "order", "having", "limit", "and", "or", "not", "null", "as", "index",
            "primary", "key", "SELECT", "FROM", "WHERE", "INSERT", "INTO", "VALUES", "UPDATE",
            "SET", "DELETE", "CREATE", "TABLE", "DROP", "ALTER", "JOIN", "ON", "GROUP", "BY",
            "ORDER", "LIMIT", "AND", "OR", "NOT", "NULL", "AS",
        ],
        line_comments: &["--"],
        block_comment: Some(("/*", "*/")),
        quotes: &['\'', '"'],
    },
    Grammar {
        names: &["lua"],
        keywords: &[
            "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in",
            "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
        ],
        line_comments: &["--"],
        block_comment: None,
        quotes: &['"', '\''],
    },
    Grammar {
        names: &["php"],
        keywords: &[
            "class",
            "echo",
            "else",
            "elseif",
            "foreach",
            "function",
            "if",
            "namespace",
            "new",
            "null",
            "private",
            "protected",
            "public",
            "return",
            "static",
            "use",
            "while",
        ],
        line_comments: &["//", "#"],
        block_comment: Some(("/*", "*/")),
        quotes: &['"', '\''],
    },
    Grammar {
        names: &["css", "scss", "less"],
        keywords: &["important", "inherit", "initial", "none", "auto"],
        line_comments: &[],
        block_comment: Some(("/*", "*/")),
        quotes: &['"', '\''],
    },
];

const KEYWORD: Color = Color::Magenta;
const STRING: Color = Color::Green;
const COMMENT: Color = Color::DarkGrey;
const NUMBER: Color = Color::Yellow;

pub(super) fn named(tag: &str) -> Option<&'static Grammar> {
    let tag = tag
        .trim()
        .split(|ch: char| ch.is_whitespace() || ch == ',' || ch == '{')
        .next()?
        .trim_start_matches('.')
        .to_ascii_lowercase();
    GRAMMARS
        .iter()
        .find(|grammar| grammar.names.contains(&tag.as_str()))
}

pub(super) fn for_path(path: &str) -> Option<&'static Grammar> {
    let path = Path::new(path.trim());
    match path.file_name()?.to_str()? {
        "Makefile" | "Dockerfile" => named("sh"),
        "Cargo.lock" => named("toml"),
        _ => named(path.extension()?.to_str()?),
    }
}

pub(super) fn colors(line: &str, grammar: &Grammar) -> Vec<Option<Color>> {
    let chars: Vec<char> = line.chars().collect();
    let mut colors = vec![None; chars.len()];
    let starts = |at: usize, token: &str| {
        token
            .chars()
            .enumerate()
            .all(|(offset, ch)| chars.get(at + offset) == Some(&ch))
    };
    let word = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if grammar
            .line_comments
            .iter()
            .any(|token| starts(index, token))
        {
            colors[index..].fill(Some(COMMENT));
            break;
        }
        if let Some((open, close)) = grammar.block_comment
            && starts(index, open)
        {
            let mut end = index + open.chars().count();
            while end < chars.len() && !starts(end, close) {
                end += 1;
            }
            end = (end + close.chars().count()).min(chars.len());
            colors[index..end].fill(Some(COMMENT));
            index = end;
            continue;
        }
        if grammar.quotes.contains(&ch) {
            let mut end = index + 1;
            while end < chars.len() && chars[end] != ch {
                end += if chars[end] == '\\' { 2 } else { 1 };
            }
            end = (end + 1).min(chars.len());
            colors[index..end].fill(Some(STRING));
            index = end;
            continue;
        }
        if word(ch) {
            let mut end = index;
            while end < chars.len() && (word(chars[end]) || chars[end] == '.' && end > index) {
                end += 1;
            }
            let text: String = chars[index..end].iter().collect();
            let color = if ch.is_ascii_digit() {
                Some(NUMBER)
            } else if grammar.keywords.contains(&text.as_str()) {
                Some(KEYWORD)
            } else {
                None
            };
            if color.is_none() && text.contains('.') {
                end = index + text.find('.').expect("dotted word");
            }
            colors[index..end].fill(color);
            index = end;
            continue;
        }
        index += 1;
    }
    colors
}

pub(super) fn foreground(color: Option<Color>) -> String {
    match color.map(super::theme::color) {
        None | Some(Color::Reset) => "\x1b[39m".into(),
        Some(color) => format!(
            "\x1b[{}m",
            crossterm::style::Colored::ForegroundColor(color)
        ),
    }
}

pub(super) fn paint(text: &str, skip: usize, grammar: &Grammar, base: Color) -> String {
    let code: String = text.chars().skip(skip).collect();
    let mut painted: String = text.chars().take(skip).collect();
    let mut current = None;
    for (ch, color) in code.chars().zip(colors(&code, grammar)) {
        if color != current {
            painted.push_str(&foreground(color.or(Some(base))));
            current = color;
        }
        painted.push(ch);
    }
    if current.is_some() {
        painted.push_str(&foreground(Some(base)));
    }
    painted
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Strike {
    Plain,
    Marker,
    Struck,
}

pub(super) fn strikethrough(line: &str) -> Option<Vec<Strike>> {
    let chars: Vec<char> = line.chars().collect();
    let tilde = |index: usize| chars.get(index) == Some(&'~');
    let markers: Vec<usize> = (0..chars.len().saturating_sub(1))
        .filter(|&index| {
            tilde(index)
                && tilde(index + 1)
                && (index == 0 || !tilde(index - 1))
                && !tilde(index + 2)
        })
        .collect();
    let mut marks = vec![Strike::Plain; chars.len()];
    let mut found = false;
    let mut open: Option<usize> = None;
    for marker in markers {
        match open {
            Some(start)
                if marker > start + 2
                    && !chars[start + 2].is_whitespace()
                    && !chars[marker - 1].is_whitespace() =>
            {
                marks[start..start + 2].fill(Strike::Marker);
                marks[start + 2..marker].fill(Strike::Struck);
                marks[marker..marker + 2].fill(Strike::Marker);
                found = true;
                open = None;
            }
            _ => open = Some(marker),
        }
    }
    found.then_some(marks)
}

pub(super) fn strike_text(line: &str) -> Option<String> {
    let marks = strikethrough(line)?;
    let mut text = String::with_capacity(line.len());
    let mut struck = false;
    for (ch, mark) in line.chars().zip(marks) {
        match mark {
            Strike::Marker => continue,
            Strike::Struck if !struck => text.push_str("\x1b[9m"),
            Strike::Plain if struck => text.push_str("\x1b[29m"),
            _ => {}
        }
        struck = mark == Strike::Struck;
        text.push(ch);
    }
    if struck {
        text.push_str("\x1b[29m");
    }
    Some(text)
}

#[derive(Clone, Copy)]
pub(super) struct Fences {
    open: Option<(char, usize, Option<&'static Grammar>)>,
}

impl Fences {
    pub(super) fn new() -> Self {
        Self { open: None }
    }

    pub(super) fn open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn code(&mut self, line: &str) -> Option<&'static Grammar> {
        let content = line.trim_start_matches(' ');
        let fence = (line.len() - content.len() <= 3)
            .then(|| content.chars().next())
            .flatten()
            .filter(|marker| matches!(marker, '`' | '~'))
            .map(|marker| {
                let count = content.chars().take_while(|&ch| ch == marker).count();
                (marker, count, content[count..].trim())
            })
            .filter(|(_, count, _)| *count >= 3);
        match (self.open, fence) {
            (Some((marker, count, _)), Some((close, length, rest)))
                if close == marker && length >= count && rest.is_empty() =>
            {
                self.open = None;
                None
            }
            (Some((_, _, grammar)), _) => grammar,
            (None, Some((marker, count, info))) => {
                self.open = Some((marker, count, named(info)));
                None
            }
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(line: &str, grammar: &Grammar) -> Vec<(String, Option<Color>)> {
        let colors = colors(line, grammar);
        let mut spans: Vec<(String, Option<Color>)> = Vec::new();
        for (ch, color) in line.chars().zip(colors) {
            match spans.last_mut() {
                Some((text, last)) if *last == color => text.push(ch),
                _ => spans.push((ch.to_string(), color)),
            }
        }
        spans
    }

    #[test]
    fn rust_lines_color_keywords_strings_numbers_and_comments() {
        let rust = named("rust").unwrap();
        assert_eq!(
            spans(r#"let name = "a\"b"; // note 1"#, rust),
            [
                ("let".into(), Some(KEYWORD)),
                (" name = ".into(), None),
                (r#""a\"b""#.into(), Some(STRING)),
                ("; ".into(), None),
                ("// note 1".into(), Some(COMMENT)),
            ]
        );
        assert_eq!(
            spans("x = 3.5 /* c */ + letter", rust),
            [
                ("x = ".into(), None),
                ("3.5".into(), Some(NUMBER)),
                (" ".into(), None),
                ("/* c */".into(), Some(COMMENT)),
                (" + letter".into(), None),
            ]
        );
    }

    #[test]
    fn painted_lines_keep_their_prefix_and_return_to_the_base_color() {
        let rust = named("rust").unwrap();
        let painted = paint("12 │ fn main() {}", 5, rust, Color::White);
        assert!(painted.starts_with("12 │ \x1b["));
        assert_eq!(
            super::super::mouse::plain_row(&painted),
            "12 │ fn main() {}"
        );
        assert_eq!(paint("plain", 0, rust, Color::White), "plain");
    }

    #[test]
    fn strikethrough_spans_need_closed_markers_hugging_text() {
        use Strike::{Marker as M, Plain as P, Struck as S};
        assert_eq!(
            strikethrough("a ~~no~~ b").unwrap(),
            [P, P, M, M, S, S, M, M, P, P]
        );
        assert!(strikethrough("~~ spaced ~~").is_none());
        assert!(strikethrough("~~~fence").is_none());
        assert!(strikethrough("only ~~open").is_none());
        assert_eq!(
            strike_text("a ~~no~~ b ~~x~~").unwrap(),
            "a \x1b[9mno\x1b[29m b \x1b[9mx\x1b[29m"
        );
    }

    #[test]
    fn grammars_are_found_from_fence_tags_and_file_paths() {
        assert!(std::ptr::eq(
            named("ts").unwrap(),
            named("JavaScript").unwrap()
        ));
        assert!(std::ptr::eq(
            named("python title=x.py").unwrap(),
            named("py").unwrap()
        ));
        assert!(std::ptr::eq(
            for_path("src/main.rs").unwrap(),
            named("rust").unwrap()
        ));
        assert!(for_path("notes.txt").is_none());
        assert!(named("").is_none());
    }

    #[test]
    fn fences_report_the_grammar_only_for_lines_inside_the_block() {
        let mut fences = Fences::new();
        let lines = ["Intro", "```py", "x = 1", "  ``", "```", "after"];
        let found: Vec<bool> = lines
            .iter()
            .map(|line| fences.code(line).is_some())
            .collect();
        assert_eq!(found, [false, false, true, true, false, false]);
        let mut unknown = Fences::new();
        assert!(unknown.code("~~~").is_none());
        assert!(unknown.code("plain code").is_none());
    }
}
