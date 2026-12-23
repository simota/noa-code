use std::fmt::Write;
use std::ops::Range;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;

use noa_code_core::instruction_markdown::InstructionMarkdown;

const MAX_CHARACTERS: usize = 100_000;
const MAX_LINES: usize = 1_000;
pub(super) const END_LINK: &str = "\x1b]8;;\x1b\\";

#[derive(Clone, PartialEq)]
pub(crate) struct Host(String);

pub(super) struct Reference {
    pub(super) span: Range<usize>,
    pub(super) url: String,
}

#[derive(Clone, PartialEq)]
pub(super) struct Issue {
    span: Range<usize>,
    locator: Arc<str>,
}

pub(super) struct ReplyBlock {
    pub(super) text: String,
    pub(super) issues: Vec<Issue>,
}

pub(super) fn reply_blocks<'a>(chunks: impl IntoIterator<Item = &'a str>) -> Vec<ReplyBlock> {
    let mut blocks: Vec<_> = chunks
        .into_iter()
        .map(|text| ReplyBlock {
            text: super::safe_text(text),
            issues: Vec::new(),
        })
        .collect();
    if let [block] = blocks.as_mut_slice() {
        block.issues = Issue::find(&block.text);
        return blocks;
    }
    if !blocks.iter().any(|block| block.text.contains('#'))
        || !reply_fits(blocks.iter().map(|block| block.text.as_str()))
    {
        return blocks;
    }
    let text: String = blocks.iter().map(|block| block.text.as_str()).collect();
    let mut issues = Issue::find(&text).into_iter().peekable();
    let mut offset = 0;
    for block in &mut blocks {
        let end = offset + block.text.len();
        while let Some(issue) = issues.peek().filter(|issue| issue.span.start < end) {
            let span = issue.span.start.max(offset) - offset..issue.span.end.min(end) - offset;
            if !span.is_empty() {
                block.issues.push(Issue {
                    span,
                    locator: issue.locator.clone(),
                });
            }
            if issue.span.end > end {
                break;
            }
            issues.next();
        }
        offset = end;
    }
    blocks
}

impl Host {
    pub(crate) fn for_directory(cwd: &Path) -> Option<Self> {
        if !enabled() {
            return None;
        }
        let git = |args: &[&str]| {
            let output = crate::worktree::git(cwd)
                .args(args)
                .stderr(Stdio::null())
                .output()
                .ok()?;
            output.status.success().then_some(())?;
            String::from_utf8(output.stdout).ok()
        };
        let remote_url = |name: &str| {
            git(&[
                "config",
                "--local",
                "--no-includes",
                "--get",
                &format!("remote.{name}.url"),
            ])
        };
        let remote = remote_url("origin").or_else(|| {
            let names = git(&["remote"])?;
            let name = names.trim_end_matches('\n');
            (!name.is_empty() && !name.contains('\n')).then(|| remote_url(name))?
        })?;
        Self::from_remote(remote.trim_end_matches('\n'))
    }

    pub(crate) fn from_remote(remote: &str) -> Option<Self> {
        let (host, _) = crate::worktree::remote_host_and_path(remote)?;
        Self::new(host)
    }

    pub(super) fn new(host: String) -> Option<Self> {
        (!matches!(
            host.as_str(),
            "bitbucket.org" | "codeberg.org" | "gitea.com"
        ))
        .then_some(Self(host))
    }

    pub(super) fn references(&self, text: &str) -> Vec<Reference> {
        self.resolve(&Issue::find(text))
    }

    pub(super) fn resolve(&self, issues: &[Issue]) -> Vec<Reference> {
        let destination = if self.0 == "gitlab.com" {
            "-/issues"
        } else {
            "issues"
        };
        issues
            .iter()
            .map(|issue| {
                let (repo, number) = issue.locator.split_once('#').expect("issue reference");
                Reference {
                    span: issue.span.clone(),
                    url: format!("https://{}/{repo}/{destination}/{number}", self.0),
                }
            })
            .collect()
    }

    pub(crate) fn decorate_tail(&self, text: &str, start: usize) -> String {
        let mut rendered = String::new();
        let mut cursor = start;
        for link in self
            .references(text)
            .into_iter()
            .filter(|link| link.span.start >= start)
        {
            rendered.push_str(&text[cursor..link.span.start]);
            open_link(&mut rendered, &link.url);
            rendered.push_str(&text[link.span.clone()]);
            rendered.push_str(END_LINK);
            cursor = link.span.end;
        }
        rendered.push_str(&text[cursor..]);
        rendered
    }
}

impl Issue {
    fn find(text: &str) -> Vec<Self> {
        if too_long(text) || !has_reference(text) {
            return Vec::new();
        }
        let (_, indexed) = InstructionMarkdown::parse_indexed(text);
        let mut indexed = indexed.into_iter().peekable();
        let mut start = 0;
        let mut offset = 0;
        let mut links = Vec::new();
        for (index, line) in text.split_inclusive('\n').enumerate() {
            let fenced = indexed
                .next_if(|source| source.number == index + 1)
                .is_none_or(|source| source.fenced);
            if fenced || line.trim().is_empty() {
                Self::find_in_prose(&text[start..offset], start, &mut links);
                start = offset + line.len();
            }
            offset += line.len();
        }
        Self::find_in_prose(&text[start..], start, &mut links);
        links
    }

    fn find_in_prose(mut prose: &str, mut offset: usize, links: &mut Vec<Self>) {
        let mut cursor = 0;
        while let Some(relative) = prose[cursor..].find('\x60') {
            let tick = cursor + relative;
            let count = tick_count(&prose[tick..]);
            cursor = tick + count;
            let escaped = prose[..tick]
                .bytes()
                .rev()
                .take_while(|&byte| byte == b'\\')
                .count();
            if !escaped.is_multiple_of(2) {
                cursor = tick + 1;
                continue;
            }
            if let Some(end) = closing_ticks(&prose[cursor..], count) {
                Self::find_in_text(&prose[..tick], offset, links);
                let skip = cursor + end;
                prose = &prose[skip..];
                offset += skip;
                cursor = 0;
            }
        }
        Self::find_in_text(prose, offset, links);
    }

    fn find_in_text(text: &str, offset: usize, links: &mut Vec<Self>) {
        links.extend(reference_spans(text).map(|span| Self {
            locator: Arc::from(&text[span.clone()]),
            span: offset + span.start..offset + span.end,
        }));
    }
}

pub(crate) fn request_links_enabled() -> bool {
    !super::screen_reader::enabled()
        && std::env::var_os("FORCE_HYPERLINK").as_deref() != Some(std::ffi::OsStr::new("0"))
}

fn enabled() -> bool {
    if super::screen_reader::enabled() {
        return false;
    }
    match std::env::var("FORCE_HYPERLINK").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => {
            matches!(
                std::env::var("TERM_PROGRAM").as_deref(),
                Ok("iTerm.app" | "WezTerm" | "vscode" | "ghostty" | "Ghostty" | "WarpTerminal")
            ) || matches!(
                std::env::var("TERM").as_deref(),
                Ok("xterm-kitty"
                    | "xterm-ghostty"
                    | "foot"
                    | "foot-extra"
                    | "wezterm"
                    | "xterm-wezterm")
            ) || std::env::var("VTE_VERSION")
                .ok()
                .and_then(|version| version.parse::<u32>().ok())
                .is_some_and(|version| version >= 5000)
                || std::env::var_os("WT_SESSION").is_some()
        }
    }
}

fn too_long(text: &str) -> bool {
    text.len() > MAX_CHARACTERS && text.chars().nth(MAX_CHARACTERS).is_some()
        || text.lines().nth(MAX_LINES).is_some()
}

fn reply_fits<'a>(chunks: impl IntoIterator<Item = &'a str>) -> bool {
    let mut characters = 0;
    let mut newlines = 0;
    for chunk in chunks.into_iter().filter(|chunk| !chunk.is_empty()) {
        characters += chunk.chars().count();
        newlines += chunk.bytes().filter(|&byte| byte == b'\n').count();
        if over_limit(characters, newlines + usize::from(!chunk.ends_with('\n'))) {
            return false;
        }
    }
    true
}

pub(super) fn over_limit(characters: usize, lines: usize) -> bool {
    characters > MAX_CHARACTERS || lines > MAX_LINES
}

pub(super) fn has_reference(text: &str) -> bool {
    reference_spans(text).next().is_some()
}

pub(super) fn open_link(out: &mut String, url: &str) {
    let _ = write!(out, "\x1b]8;;{url}\x1b\\");
}

fn reference_spans(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let part = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.');
    text.match_indices('#').filter_map(move |(hash, _)| {
        let prefix = text[..hash]
            .bytes()
            .rev()
            .take_while(|&byte| part(byte) || byte == b'/');
        let start = hash - prefix.count();
        let (owner, repo) = text[start..hash].split_once('/')?;
        if matches!(owner, "" | "." | "..") || matches!(repo, "" | "." | "..") || repo.contains('/')
        {
            return None;
        }
        let digits = text[hash + 1..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let end = hash + 1 + digits;
        if digits == 0
            || text.as_bytes().get(end).is_some_and(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'/' | b'#')
            })
        {
            return None;
        }
        Some(start..end)
    })
}

fn tick_count(text: &str) -> usize {
    text.bytes().take_while(|&byte| byte == b'\x60').count()
}

fn closing_ticks(mut rest: &str, count: usize) -> Option<usize> {
    let len = rest.len();
    while let Some(tick) = rest.find('\x60') {
        let run = tick_count(&rest[tick..]);
        rest = &rest[tick + run..];
        if run == count {
            return Some(len - rest.len());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_links_skip_variable_ticks_multiline_spans_and_quoted_fences() {
        let host = Host::new("code.example.test".into()).unwrap();
        let text = "See **team/app#12** and #13, not a/b/c#14.
The span \x60\x60team/app#15
and \x60team/app#16\x60\x60 ends here.

> \x60\x60\x60rust
> team/app#17
> \x60\x60\x60

An unmatched \x60 leaves team/app#18 in prose.
https://example.test/team/app#19 is already a URL.";
        let links = host.references(text);
        assert_eq!(links.len(), 2);
        assert_eq!(&text[links[0].span.clone()], "team/app#12");
        assert_eq!(links[0].url, "https://code.example.test/team/app/issues/12");
        assert_eq!(&text[links[1].span.clone()], "team/app#18");
    }

    #[test]
    fn issue_links_exclude_unsupported_forges_and_oversized_replies() {
        for host in ["bitbucket.org", "codeberg.org", "gitea.com"] {
            assert!(Host::new(host.to_owned()).is_none());
        }
        let host = Host::new("github.com".into()).unwrap();
        let lines = format!("team/app#1\n{}", "next\n".repeat(1_000));
        assert!(host.references(&lines).is_empty());
        let characters = format!("team/app#2 {}", "あ".repeat(100_000));
        assert!(host.references(&characters).is_empty());
        let short = format!("team/app#3 {}", "あ".repeat(50_000));
        assert_eq!(host.references(&short).len(), 1);
    }
}
