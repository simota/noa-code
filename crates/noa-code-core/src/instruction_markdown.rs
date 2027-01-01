use std::path::{Component, Path, PathBuf};

use crate::{Block, Message, Role};

// https://code.claude.com/docs/en/memory#import-additional-files
pub const MAX_IMPORT_DEPTH: usize = 4;
pub const PROJECT_INSTRUCTION_PREFIX: &str = "\n\n<project_instructions file=\"";
pub const PROJECT_INSTRUCTION_SUFFIX: &str = "\n</project_instructions>";
pub const USER_INSTRUCTION_PREFIX: &str = "\n\n<user_instructions file=\"";
pub const USER_INSTRUCTION_SUFFIX: &str = "\n</user_instructions>";
pub const SESSION_INSTRUCTIONS_START: &str = "<session_instructions>\n";
pub const SESSION_INSTRUCTIONS_END: &str = "\n</session_instructions>";
pub const SYSTEM_PROMPT_DYNAMIC_BOUNDARY: &str = "__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__";

pub fn split_system_prompt(system: &str) -> Option<(&str, String)> {
    let is_boundary =
        |line: &str| line.trim_end_matches(['\r', '\n']) == SYSTEM_PROMPT_DYNAMIC_BOUNDARY;
    let mut offset = 0;
    for line in system.split_inclusive('\n') {
        let end = offset + line.len();
        if is_boundary(line) {
            let dynamic: String = system[end..]
                .split_inclusive('\n')
                .filter(|line| !is_boundary(line))
                .collect();
            return Some((
                system[..offset].trim_matches(['\r', '\n']),
                dynamic.trim_matches(['\r', '\n']).to_owned(),
            ));
        }
        offset = end;
    }
    None
}

pub fn relocated_system_contexts(messages: &[Message]) -> impl DoubleEndedIterator<Item = &str> {
    messages
        .iter()
        .filter(|message| message.role == Role::User)
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ModelContext(text)
                if text.starts_with(SESSION_INSTRUCTIONS_START)
                    && text.ends_with(SESSION_INSTRUCTIONS_END) =>
            {
                Some(text.as_str())
            }
            _ => None,
        })
}

pub fn compact_instructions(mut prompt: &str) -> String {
    let frames = [
        (USER_INSTRUCTION_PREFIX, USER_INSTRUCTION_SUFFIX),
        (PROJECT_INSTRUCTION_PREFIX, PROJECT_INSTRUCTION_SUFFIX),
    ];
    let mut sections = Vec::new();
    while let Some((start, prefix, suffix)) = frames
        .iter()
        .filter_map(|&(prefix, suffix)| prompt.find(prefix).map(|start| (start, prefix, suffix)))
        .min_by_key(|&(start, ..)| start)
    {
        let Some((guide, rest)) = prompt[start + prefix.len()..].split_once("\">\n") else {
            break;
        };
        let Some((body, remaining)) = rest.split_once(suffix) else {
            break;
        };
        prompt = remaining;
        if matches!(
            Path::new(guide).file_name().and_then(|name| name.to_str()),
            Some("CLAUDE.md" | "CLAUDE.local.md" | "AGENTS.md")
        ) {
            let guidance = compact_sections(body);
            if !guidance.is_empty() {
                sections.push(guidance);
            }
        }
    }
    sections.join("\n\n")
}

fn compact_sections(text: &str) -> String {
    let (markdown, indexed) = InstructionMarkdown::parse_indexed(text);
    let mut lines = markdown.body.split_inclusive('\n').zip(indexed).peekable();
    let mut offset = 0;
    let mut section = None;
    let mut sections = Vec::new();
    while let Some((line, info)) = lines.next() {
        let heading_at = offset;
        offset += line.len();
        if info.fenced {
            continue;
        }
        let heading = atx_heading(line).or_else(|| {
            let title = unindented(line)?.trim();
            if title.is_empty() || title.starts_with(['>', '#', '-', '*', '+', '<']) {
                return None;
            }
            let &(underline, info) = lines.peek()?;
            if info.fenced {
                return None;
            }
            let marker = unindented(underline)?.trim_end();
            let level = match marker.as_bytes().first() {
                Some(b'=') if marker.bytes().all(|byte| byte == b'=') => 1,
                Some(b'-') if marker.bytes().all(|byte| byte == b'-') => 2,
                _ => return None,
            };
            lines.next();
            offset += underline.len();
            Some((level, title))
        });
        if let Some((level, title)) = heading {
            if let Some((parent, start)) = section
                && level <= parent
            {
                sections.push(markdown.body[start..heading_at].trim());
                section = None;
            }
            if section.is_none() && title.eq_ignore_ascii_case("Compact Instructions") {
                section = Some((level, offset));
            }
        }
    }
    if let Some((_, start)) = section {
        sections.push(markdown.body[start..].trim());
    }
    sections.retain(|section| !section.is_empty());
    sections.join("\n\n")
}

pub fn unindented(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    (line.len() - trimmed.len() <= 3).then_some(trimmed)
}

fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let line = unindented(line)?.trim_end();
    let rest = line.trim_start_matches('#');
    let level = line.len() - rest.len();
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let heading = rest.trim_start();
    let without_closing = heading.trim_end_matches('#');
    let title = if without_closing.ends_with([' ', '\t']) {
        without_closing.trim_end()
    } else {
        heading
    };
    Some((level, title))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstructionMemory {
    User,
    Project,
    Local,
}

impl InstructionMemory {
    pub fn name(self) -> &'static str {
        match self {
            Self::User => "User",
            Self::Project => "Project",
            Self::Local => "Local",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum InstructionReason {
    SessionStart,
    Compact,
    NestedTraversal,
    PathGlobMatch(Vec<String>),
    Include(PathBuf),
}

impl InstructionReason {
    pub fn name(&self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::Compact => "compact",
            Self::NestedTraversal => "nested_traversal",
            Self::PathGlobMatch(_) => "path_glob_match",
            Self::Include(_) => "include",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct InstructionLoad {
    pub file: PathBuf,
    pub memory: InstructionMemory,
    pub reason: InstructionReason,
    pub trigger: Option<PathBuf>,
}

pub struct InstructionAttachment {
    pub text: String,
    pub load: InstructionLoad,
}

#[derive(Clone, Copy, Default)]
pub enum ExternalInstructions<'a> {
    #[default]
    Blocked,
    Discover(&'a dyn Fn(&Path)),
    Approved,
}

impl ExternalInstructions<'_> {
    pub fn permits(self, target: &Path, requestable: bool) -> bool {
        match self {
            Self::Approved => true,
            Self::Discover(found) if requestable => {
                found(target);
                false
            }
            _ => false,
        }
    }
}

pub struct InstructionMarkdown {
    pub body: String,
    imports: Vec<PathBuf>,
}

#[derive(Clone, Copy)]
pub struct InstructionLine {
    pub number: usize,
    pub fenced: bool,
}

impl InstructionMarkdown {
    pub fn parse(text: &str) -> Self {
        Self::parse_lines(text, |_| {})
    }

    pub fn parse_indexed(text: &str) -> (Self, Vec<InstructionLine>) {
        let mut lines = Vec::new();
        let markdown = Self::parse_lines(text, |line| lines.push(line));
        (markdown, lines)
    }

    fn parse_lines(text: &str, mut record: impl FnMut(InstructionLine)) -> Self {
        let text = text.trim_start_matches('\u{feff}');
        let mut body = String::with_capacity(text.len());
        let mut imports = Vec::new();
        let mut prose_start = 0;
        let mut offset = 0;
        let mut fenced = None;
        let mut comment = false;
        for (index, line) in text.split_inclusive('\n').enumerate() {
            let number = index + 1;
            let start = offset;
            offset += line.len();
            let (quotes, directive) = block_directive(line);
            if comment {
                comment = !line.contains("-->");
                prose_start = offset;
                continue;
            }
            if let Some((fence, quote_depth)) = fenced
                && quotes >= quote_depth
            {
                body.push_str(line);
                record(InstructionLine {
                    number,
                    fenced: true,
                });
                if directive.is_some_and(|line| CodeFence::closed_by(fence, line)) {
                    fenced = None;
                }
                prose_start = offset;
                continue;
            }
            fenced = None;
            if let Some(rest) = directive.and_then(|line| line.strip_prefix("<!--")) {
                find_imports(&text[prose_start..start], &mut imports);
                comment = !rest.contains("-->");
                prose_start = offset;
                continue;
            }
            if let Some((fence, _)) = directive.and_then(CodeFence::open) {
                find_imports(&text[prose_start..start], &mut imports);
                fenced = Some((fence, quotes));
                prose_start = offset;
            } else if line.trim().is_empty() {
                find_imports(&text[prose_start..start], &mut imports);
                prose_start = offset;
            }
            body.push_str(line);
            record(InstructionLine {
                number,
                fenced: fenced.is_some(),
            });
        }
        find_imports(&text[prose_start..], &mut imports);
        Self { body, imports }
    }

    pub fn resolve_imports(&self, containing: &Path, home: Option<&Path>) -> Vec<PathBuf> {
        let Some(directory) = containing.parent() else {
            return Vec::new();
        };
        self.imports
            .iter()
            .filter_map(|path| {
                if let Ok(relative) = path.strip_prefix("~") {
                    home.map(|home| home.join(relative))
                } else {
                    Some(directory.join(path))
                }
            })
            .map(|path| {
                let mut resolved = PathBuf::new();
                for component in path.components() {
                    match component {
                        Component::ParentDir if resolved.is_absolute() => {
                            resolved.pop();
                        }
                        component => resolved.push(component),
                    }
                }
                resolved
            })
            .collect()
    }

    pub fn has_imports(&self) -> bool {
        !self.imports.is_empty()
    }
}

fn block_directive(mut line: &str) -> (usize, Option<&str>) {
    let mut quotes = 0;
    loop {
        let Some(trimmed) = unindented(line) else {
            return (quotes, None);
        };
        if let Some(rest) = trimmed.strip_prefix('>') {
            quotes += 1;
            line = rest.strip_prefix(' ').unwrap_or(rest);
            continue;
        }
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        let rest = if digits != 0 && digits <= 9 {
            trimmed[digits..].strip_prefix(['.', ')'])
        } else {
            trimmed.strip_prefix(['-', '+', '*'])
        };
        if let Some(rest) = rest.and_then(|rest| rest.strip_prefix([' ', '\t'])) {
            line = rest;
        } else {
            return (quotes, Some(trimmed));
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CodeFence {
    marker: u8,
    count: usize,
}

impl CodeFence {
    fn read(line: &str) -> Option<(Self, &str)> {
        let marker = match line.as_bytes().first()? {
            marker @ (b'`' | b'~') => *marker,
            _ => return None,
        };
        let count = line.bytes().take_while(|&byte| byte == marker).count();
        (count >= 3).then_some((Self { marker, count }, line[count..].trim()))
    }

    pub fn open(line: &str) -> Option<(Self, &str)> {
        Self::read(line).filter(|(fence, info)| fence.marker != b'`' || !info.contains('`'))
    }

    pub fn closed_by(self, line: &str) -> bool {
        Self::read(line).is_some_and(|(close, rest)| {
            close.marker == self.marker && close.count >= self.count && rest.is_empty()
        })
    }
}

fn find_imports(mut prose: &str, imports: &mut Vec<PathBuf>) {
    let mut previous = None;
    while let Some(ch) = prose.chars().next() {
        prose = &prose[ch.len_utf8()..];
        match ch {
            '\\' if prose.starts_with(['`', '@', '\\']) => prose = &prose[1..],
            '`' => {
                let run = prose.bytes().take_while(|&byte| byte == b'`').count() + 1;
                prose = &prose[run - 1..];
                if let Some(end) = end_of_code_span(prose, run) {
                    prose = &prose[end..];
                }
            }
            '<' if prose.starts_with("!--") => {
                if let Some((_, rest)) = prose.split_once("-->") {
                    prose = rest;
                }
            }
            '@' if previous.is_none_or(char::is_whitespace) && !prose.starts_with('[') => {
                let (path, rest) = import_path(prose);
                if !path.is_empty() {
                    if !path.starts_with("//") && !path.starts_with("\\\\") {
                        let path = PathBuf::from(path);
                        if text_import(&path) {
                            imports.push(path);
                        }
                    }
                    prose = rest;
                }
            }
            _ => {}
        }
        previous = Some(ch);
    }
}

fn end_of_code_span(mut prose: &str, length: usize) -> Option<usize> {
    let start = prose.len();
    while let Some(tick) = prose.find('`') {
        let count = prose[tick..]
            .bytes()
            .take_while(|&byte| byte == b'`')
            .count();
        prose = &prose[tick + count..];
        if count == length {
            return Some(start - prose.len());
        }
    }
    None
}

fn import_path(mut prose: &str) -> (String, &str) {
    let mut path = String::new();
    while let Some(ch) = prose.chars().next() {
        if ch.is_whitespace() || "\"'`".contains(ch) {
            break;
        }
        prose = &prose[ch.len_utf8()..];
        if ch == '\\'
            && let Some(rest) = prose.strip_prefix(' ')
        {
            path.push(' ');
            prose = rest;
        } else {
            path.push(ch);
        }
    }
    (path, prose)
}

fn text_import(path: &Path) -> bool {
    let Some(extension) = path.extension() else {
        return true;
    };
    const EXTENSIONS: &str = "txt md rst adoc org tex html htm css scss sass less json yaml yml \
        toml xml ini cfg conf config env properties csv log lock sql graphql gql proto sh bash \
        fish zsh bat cmd ps1 mjs cjs js jsx ts tsx vue svelte astro rs go py pyi pyw rb erb php pl \
        pm lua r swift c h cc cpp cxx hpp hxx cs java kt kts scala gradle dart ex exs erl hrl hs \
        lhs ml mli clj cljs cljc edn make cmake diff patch";
    let extension = extension.to_string_lossy();
    EXTENSIONS
        .split_ascii_whitespace()
        .any(|allowed| extension.eq_ignore_ascii_case(allowed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_prompt_boundary_preserves_fixed_prefix_and_dynamic_content() {
        for newline in ["\n", "\r\n"] {
            let system = format!(
                "{newline}固定指示{newline}{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}{newline}\
                 session one{newline}{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}{newline}session two{newline}"
            );
            assert_eq!(
                split_system_prompt(&system),
                Some(("固定指示", format!("session one{newline}session two")))
            );
        }
    }

    #[test]
    fn system_prompt_boundary_distinguishes_empty_fixed_and_dynamic_sections() {
        for (system, fixed, dynamic) in [
            (SYSTEM_PROMPT_DYNAMIC_BOUNDARY.to_owned(), "", ""),
            (
                format!("{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\nChanging session"),
                "",
                "Changing session",
            ),
            (
                format!("Fixed\n{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}"),
                "Fixed",
                "",
            ),
        ] {
            assert_eq!(split_system_prompt(&system), Some((fixed, dynamic.into())));
        }
    }

    #[test]
    fn system_prompt_boundary_only_matches_complete_lines() {
        for system in [
            String::new(),
            "\nUnchanged instructions\n".into(),
            format!("Mention {SYSTEM_PROMPT_DYNAMIC_BOUNDARY} literally"),
            format!(" {SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\nIndented marker"),
            format!("{SYSTEM_PROMPT_DYNAMIC_BOUNDARY} \nTrailing space"),
        ] {
            assert_eq!(split_system_prompt(&system), None);
        }
    }

    #[test]
    fn compact_instructions_use_only_sections_of_loaded_guides() {
        let prompt = format!(
            "## Compact Instructions\nUnframed instructions.\
             {USER_INSTRUCTION_PREFIX}CLAUDE.md\">\n\
             Compact Instructions\n====================\nRemember decisions.\n\
             Other\n=====\nUnrelated preferences.{USER_INSTRUCTION_SUFFIX}\
             {PROJECT_INSTRUCTION_PREFIX}.claude/rules/style.md\">\n\
             ## Compact Instructions\nA rules file is not a guide.{PROJECT_INSTRUCTION_SUFFIX}\
             {PROJECT_INSTRUCTION_PREFIX}CLAUDE.md\">\n\
             <!--\n## Compact Instructions\nA comment is not an instruction.\n-->\n\
             ## Compact Instructions ###\nRemember test failures.\n\
             ### Example\n```text\n## A literal heading\n```\n\
             ## Other\nUnrelated project instructions.{PROJECT_INSTRUCTION_SUFFIX}"
        );
        assert_eq!(
            compact_instructions(&prompt),
            concat!(
                "Remember decisions.\n\nRemember test failures.\n",
                "### Example\n```text\n## A literal heading\n```",
            )
        );
    }

    #[test]
    fn code_and_quoted_mentions_stay_literal_and_maintainer_comments_are_removed() {
        let text = concat!(
            "See @README and @Design\\ Docs/API.md plus \\@escaped, user@example.com.\n",
            "`@inline` and ``code `\n@multiline``.\n",
            "'@quoted' and @\"quoted\\ path\".\n",
            "<!-- @secret\nmaintainer note -->\n",
            "  ````example\n```\n@fenced\n<!-- preserved -->\n  ````\n",
            "> ~~~\n> @quoted-fence\n> ~~~\n- ~~~\n  @listed-fence\n  ~~~\n",
            "(@paren.md) <@angle.md> @~/guide @/opt/rules @after @../has[brackets].md @name.JSON @picture.svg @word.md.\n",
        );
        let parsed = InstructionMarkdown::parse(text);
        assert_eq!(
            parsed.resolve_imports(
                Path::new("/work/docs/CLAUDE.md"),
                Some(Path::new("/home/test"))
            ),
            [
                "/work/docs/README",
                "/work/docs/Design Docs/API.md",
                "/home/test/guide",
                "/opt/rules",
                "/work/docs/after",
                "/work/has[brackets].md",
                "/work/docs/name.JSON",
            ]
            .map(PathBuf::from)
        );
        assert!(parsed.body.contains("@fenced\n<!-- preserved -->"));
        assert!(!parsed.body.contains("maintainer note"));
    }
}
