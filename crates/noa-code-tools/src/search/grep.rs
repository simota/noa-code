use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::page::SearchPage;
use super::system_rg::{grep_with_system_rg, supports_query};
use super::walk::search_tree;
use super::{GREP_MAX_LINE_CHARS, GREP_MAX_MATCHES, search_path, search_timeout_error};
use crate::{Reader, parse, permissions};

const MAX_WORKERS: usize = 16;
const FILES_PER_WORKER: usize = 64;

#[derive(Default)]
pub struct Grep(pub(crate) Reader);

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OutputMode {
    #[default]
    FilesWithMatches,
    Content,
    Count,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GrepInput {
    pub(super) pattern: String,
    pub(super) path: Option<String>,
    pub(super) glob: Option<String>,
    #[serde(rename = "type")]
    pub(super) file_type: Option<String>,
    #[serde(default)]
    pub(super) output_mode: OutputMode,
    #[serde(default, rename = "-i")]
    pub(super) case_insensitive: bool,
    #[serde(default, rename = "-o")]
    pub(super) only_matching: bool,
    #[serde(rename = "-n")]
    pub(super) line_numbers: Option<bool>,
    #[serde(rename = "-B")]
    pub(super) before: Option<usize>,
    #[serde(rename = "-A")]
    pub(super) after: Option<usize>,
    #[serde(rename = "-C")]
    pub(super) context_flag: Option<usize>,
    pub(super) context: Option<usize>,
    pub(super) head_limit: Option<usize>,
    #[serde(default)]
    pub(super) offset: usize,
    #[serde(default)]
    pub(super) multiline: bool,
}

impl GrepInput {
    pub(super) fn context(&self) -> (usize, usize) {
        let both = self.context.or(self.context_flag).unwrap_or(0);
        (self.before.unwrap_or(both), self.after.unwrap_or(both))
    }
}

#[async_trait]
impl Tool for Grep {
    fn available(&self) -> bool {
        self.0.rules.permits_tool("grep")
    }

    fn requires_serial_execution(&self) -> bool {
        self.0.rules.read_may_ask()
    }

    fn spec(&self) -> ToolSpec {
        let mut schema = json!({
            "type": "object",
            "properties": {
                "pattern": {"type": "string", "description": "Regular expression to search for"},
                "path": {"type": "string", "description": "File or directory; defaults to the working directory"},
                "glob": {"type": "string", "description": "Limit the search to paths matching this glob"},
                "type": {"type": "string", "description": "Search a ripgrep file type such as rust or py"},
                "output_mode": {"type": "string", "enum": ["files_with_matches", "content", "count"], "default": "files_with_matches"},
                "-i": {"type": "boolean", "description": "Ignore case"},
                "-o": {"type": "boolean", "description": "Show only the matching text in content mode"},
                "-n": {"type": "boolean", "description": "Include line numbers in content mode", "default": true},
                "multiline": {"type": "boolean", "description": "Allow patterns to match across lines"}
            },
            "required": ["pattern"],
            "additionalProperties": false
        });
        for (key, description) in [
            ("-B", "Lines before each match in content mode"),
            ("-A", "Lines after each match in content mode"),
            ("-C", "Lines on each side of a match in content mode"),
            ("context", "Lines on each side of a match in content mode"),
            ("head_limit", "Number of entries to return after the offset"),
            ("offset", "Number of entries to skip"),
        ] {
            schema["properties"][key] =
                json!({"type":"integer","minimum":0,"description":description});
        }
        ToolSpec {
            name: "grep".into(),
            description: "Search file contents with a regular expression. Returns matching paths by default, or matching lines or counts. Respects repository ignore rules.".into(),
            input_schema: schema,
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let (input, requested, root) = match self
            .0
            .authorize("Grep", cx, input, None, |input| {
                let input: GrepInput = parse(input)?;
                let path = search_path(cx, input.path.as_deref())?;
                Ok((input, path))
            })
            .await
        {
            Ok(target) => target,
            Err(error) => return error,
        };
        let cwd = cx.cwd.clone();
        let rules = self.0.rules.clone();
        let timeout = rules.glob_timeout();
        match tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || {
                grep(input, &root, &requested, &cwd, rules, timeout)
            }),
        )
        .await
        {
            Ok(Ok(output)) => output,
            Ok(Err(error)) => ToolOutput::error(format!("search failed: {error}")),
            Err(_) => search_timeout_error("grep", timeout),
        }
    }
}

fn grep(
    input: GrepInput,
    root: &Path,
    requested: &Path,
    cwd: &Path,
    rules: Arc<permissions::PermissionRules>,
    timeout: Duration,
) -> ToolOutput {
    let started = Instant::now();
    let regex = match regex::RegexBuilder::new(&input.pattern)
        .case_insensitive(input.case_insensitive)
        .multi_line(input.multiline)
        .dot_matches_new_line(input.multiline)
        .build()
    {
        Ok(regex) => regex,
        Err(error) => return ToolOutput::rejected(format!("bad pattern: {error}")),
    };
    if input.only_matching && !matches!(input.output_mode, OutputMode::Content) {
        return ToolOutput::rejected("-o requires output_mode: content");
    }
    let (globs, types) = match path_filters(&input, root) {
        Ok(filters) => filters,
        Err(error) => return error,
    };
    let metadata = match std::fs::metadata(root) {
        Ok(metadata) => metadata,
        Err(error) => {
            return ToolOutput::error(format!("search failed: {}: {error}", root.display()));
        }
    };
    if !rules.use_builtin_ripgrep() && !rules.has_read_restrictions() && supports_query(&input) {
        return grep_with_system_rg(&input, root, cwd, &rules.ripgrep_binary(), timeout);
    }
    let eval_scope = rules.uses_eval_read_scope(requested, root);
    let Some(files) = candidate_files(
        search_tree(root, requested, rules.clone(), false),
        metadata.is_file(),
        &globs,
        &types,
        started,
        timeout,
    ) else {
        return search_timeout_error("grep", timeout);
    };
    let search = FileSearch {
        input: &input,
        prefilter: line_prefilter(&input),
        regex,
        root,
        requested,
        cwd,
        rules: &rules,
        eval_scope,
    };
    let Some(counted) = search.count_all(&files, started, timeout) else {
        return search_timeout_error("grep", timeout);
    };
    let mut page = SearchPage::new(input.offset, input.head_limit);
    let mut num_files = 0;
    let mut num_matches = 0;
    let mut filenames = Vec::new();
    for (path, hits) in files.iter().zip(counted) {
        let Some(mut hits) = hits else {
            continue;
        };
        if matches!(input.output_mode, OutputMode::FilesWithMatches) {
            if page.push(|| hits.shown.clone()) {
                filenames.push(hits.shown);
            }
            continue;
        }
        if matches!(input.output_mode, OutputMode::Content)
            && page.wanted() > 0
            && page.total + hits.entries > input.offset
        {
            if started.elapsed() >= timeout {
                return search_timeout_error("grep", timeout);
            }
            match search.file(path, page.wanted(), &mut Vec::new()) {
                Some(shown) => hits = shown,
                None => continue,
            }
        }
        num_files += 1;
        num_matches += hits.found;
        if matches!(input.output_mode, OutputMode::Count) {
            page.push(|| format!("{}:{}", hits.shown, hits.found));
            continue;
        }
        let mut lines = hits.lines.into_iter();
        for _ in 0..hits.entries {
            let line = lines.next();
            page.push(|| line.unwrap_or_default());
        }
    }
    grep_output(&input, &page, filenames, num_files, num_matches)
}

fn candidate_files(
    mut walk: ignore::WalkBuilder,
    single_file: bool,
    globs: &ignore::overrides::Override,
    types: &ignore::types::Types,
    started: Instant,
    timeout: Duration,
) -> Option<Vec<PathBuf>> {
    let files = Mutex::new(Vec::new());
    let expired = AtomicBool::new(false);
    walk.threads(workers(usize::MAX)).build_parallel().run(|| {
        Box::new(|entry| {
            if started.elapsed() >= timeout {
                expired.store(true, Ordering::Relaxed);
                return ignore::WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return ignore::WalkState::Continue;
            };
            let path = entry.path();
            if !entry.file_type().is_some_and(|kind| kind.is_file())
                || !single_file
                    && (globs.matched(path, false).is_ignore()
                        || types.matched(path, false).is_ignore())
            {
                return ignore::WalkState::Continue;
            }
            files
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(entry.into_path());
            ignore::WalkState::Continue
        })
    });
    if expired.load(Ordering::Relaxed) {
        return None;
    }
    let mut files = files.into_inner().unwrap_or_else(PoisonError::into_inner);
    files.sort_by_cached_key(|path| path_order(path));
    Some(files)
}

fn path_order(path: &Path) -> Vec<u8> {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|byte| {
            if std::path::is_separator(char::from(*byte)) {
                0
            } else {
                *byte
            }
        })
        .collect()
}

fn workers(files: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(MAX_WORKERS)
        .min(files.div_ceil(FILES_PER_WORKER))
        .max(1)
}

struct FileSearch<'a> {
    input: &'a GrepInput,
    regex: regex::Regex,
    prefilter: Option<regex::Regex>,
    root: &'a Path,
    requested: &'a Path,
    cwd: &'a Path,
    rules: &'a permissions::PermissionRules,
    eval_scope: bool,
}

struct FileHits {
    shown: String,
    found: usize,
    entries: usize,
    lines: Vec<String>,
}

struct Collector {
    lines: Vec<String>,
    entries: usize,
    wanted: usize,
}

impl Collector {
    fn push(&mut self, entry: impl FnOnce() -> String) {
        self.entries += 1;
        if self.lines.len() < self.wanted {
            self.lines.push(entry());
        }
    }
}

impl FileSearch<'_> {
    fn count_all(
        &self,
        files: &[PathBuf],
        started: Instant,
        timeout: Duration,
    ) -> Option<Vec<Option<FileHits>>> {
        let workers = workers(files.len());
        let next = AtomicUsize::new(0);
        let expired = AtomicBool::new(false);
        let work = || {
            let mut found = Vec::new();
            let mut buffer = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= files.len() || expired.load(Ordering::Relaxed) {
                    return found;
                }
                if started.elapsed() >= timeout {
                    expired.store(true, Ordering::Relaxed);
                    return found;
                }
                if let Some(hits) = self.file(&files[index], 0, &mut buffer) {
                    found.push((index, hits));
                }
            }
        };
        let found = if workers == 1 {
            work()
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
                handles
                    .into_iter()
                    .flat_map(|handle| match handle.join() {
                        Ok(found) => found,
                        Err(panic) => std::panic::resume_unwind(panic),
                    })
                    .collect()
            })
        };
        if expired.load(Ordering::Relaxed) {
            return None;
        }
        let mut counted: Vec<_> = files.iter().map(|_| None).collect();
        for (index, hits) in found {
            counted[index] = Some(hits);
        }
        Some(counted)
    }

    fn matching_lines<'t>(&'t self, text: &'t str) -> MatchingLines<'t> {
        let prefilter = self.prefilter.as_ref();
        MatchingLines {
            text,
            lines: text.lines().enumerate(),
            regex: &self.regex,
            prefilter,
            candidate: prefilter
                .and_then(|prefilter| prefilter.find(text).map(|found| found.start())),
        }
    }

    fn file(&self, path: &Path, wanted: usize, buffer: &mut Vec<u8>) -> Option<FileHits> {
        let input = self.input;
        let regex = &self.regex;
        let text = read_candidate(
            path,
            self.root,
            self.requested,
            self.rules,
            self.eval_scope,
            buffer,
        )?;
        if !input.multiline
            && self
                .prefilter
                .as_ref()
                .is_some_and(|prefilter| !prefilter.is_match(text))
            || text.contains('\0')
        {
            return None;
        }
        let shown = || {
            path.strip_prefix(self.cwd)
                .unwrap_or(path)
                .to_string_lossy()
                .into_owned()
        };
        let hits = |found, collector: Collector| FileHits {
            shown: shown(),
            found,
            entries: collector.entries,
            lines: collector.lines,
        };
        let mut collector = Collector {
            lines: Vec::new(),
            entries: 0,
            wanted,
        };
        if matches!(input.output_mode, OutputMode::FilesWithMatches) {
            let matched = if input.multiline {
                !text.is_empty() && regex.is_match(text)
            } else {
                self.matching_lines(text).next().is_some()
            };
            return matched.then(|| hits(1, collector));
        }
        if matches!(input.output_mode, OutputMode::Count) && !input.multiline {
            let found = self.matching_lines(text).count();
            return (found > 0).then(|| hits(found, collector));
        }
        let matching: Vec<_> = if input.multiline {
            Vec::new()
        } else {
            self.matching_lines(text).collect()
        };
        if !input.multiline && matching.is_empty() {
            return None;
        }
        let lines: Vec<_> = text.lines().collect();
        let mut matches = vec![false; lines.len()];
        let mut fragments = Vec::new();
        let found = if input.multiline {
            multiline_matches(
                text,
                regex,
                &mut matches,
                input.only_matching,
                &mut fragments,
            )
        } else {
            for index in &matching {
                matches[*index] = true;
            }
            matching.len()
        };
        if found == 0 {
            return None;
        }
        if matches!(input.output_mode, OutputMode::Content) {
            let shown = shown();
            show_content(
                input,
                regex,
                &shown,
                lines,
                matches,
                fragments,
                &mut collector,
            );
        }
        Some(hits(found, collector))
    }
}

struct MatchingLines<'a> {
    text: &'a str,
    lines: std::iter::Enumerate<std::str::Lines<'a>>,
    regex: &'a regex::Regex,
    prefilter: Option<&'a regex::Regex>,
    candidate: Option<usize>,
}

impl Iterator for MatchingLines<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        let base = self.text.as_ptr() as usize;
        for (index, line) in self.lines.by_ref() {
            let Some(prefilter) = self.prefilter else {
                if self.regex.is_match(line) {
                    return Some(index);
                }
                continue;
            };
            let end = line.as_ptr() as usize - base + line.len();
            let rest = &self.text.as_bytes()[end..];
            let next_line = if rest.starts_with(b"\n") {
                end + 1
            } else if rest.starts_with(b"\r\n") {
                end + 2
            } else {
                self.text.len() + 1
            };
            let candidate = self.candidate?;
            if candidate >= next_line {
                continue;
            }
            self.candidate = prefilter
                .find_at(self.text, next_line.min(self.text.len()))
                .filter(|_| next_line <= self.text.len())
                .map(|found| found.start());
            if self.regex.is_match(line) {
                return Some(index);
            }
        }
        None
    }
}

fn line_prefilter(input: &GrepInput) -> Option<regex::Regex> {
    let pattern = &input.pattern;
    let clears_flag = pattern.match_indices("(?").any(|(start, _)| {
        pattern[start + 2..]
            .chars()
            .find(|flag| !flag.is_ascii_alphabetic())
            == Some('-')
    });
    if input.multiline || clears_flag || pattern.contains("\\A") || pattern.contains("\\z") {
        return None;
    }
    regex::RegexBuilder::new(pattern)
        .case_insensitive(input.case_insensitive)
        .multi_line(true)
        .crlf(true)
        .dot_matches_new_line(true)
        .build()
        .ok()
}

fn read_candidate<'b>(
    path: &Path,
    root: &Path,
    requested: &Path,
    rules: &permissions::PermissionRules,
    eval_scope: bool,
    buffer: &'b mut Vec<u8>,
) -> Option<&'b str> {
    buffer.clear();
    let mut file = if eval_scope {
        let relative = path.strip_prefix(root).ok()?;
        rules.open_eval_read(&requested.join(relative), path).ok()?
    } else {
        std::fs::File::open(path).ok()?
    };
    file.read_to_end(buffer).ok()?;
    std::str::from_utf8(buffer).ok()
}

fn path_filters(
    input: &GrepInput,
    root: &Path,
) -> Result<(ignore::overrides::Override, ignore::types::Types), ToolOutput> {
    let globs = (|| {
        let mut builder = ignore::overrides::OverrideBuilder::new(root);
        if let Some(glob) = &input.glob {
            builder.add(glob)?;
        }
        builder.build()
    })();
    let globs = match globs {
        Ok(globs) => globs,
        Err(error) => return Err(ToolOutput::rejected(format!("invalid glob: {error}"))),
    };
    let mut builder = ignore::types::TypesBuilder::new();
    if let Some(file_type) = &input.file_type {
        builder.add_defaults().select(file_type);
    }
    match builder.build() {
        Ok(types) => Ok((globs, types)),
        Err(error) => Err(ToolOutput::rejected(format!("invalid file type: {error}"))),
    }
}

pub(super) fn grep_output(
    input: &GrepInput,
    page: &SearchPage,
    filenames: Vec<String>,
    num_files: usize,
    num_matches: usize,
) -> ToolOutput {
    let content = page.content.join("\n");
    let (mut formatted, mut response) = match input.output_mode {
        OutputMode::FilesWithMatches => (
            content.clone(),
            json!({
                "numFiles": filenames.len(), "filenames": filenames, "totalFiles": page.total
            }),
        ),
        OutputMode::Content => {
            let content = if content.is_empty() {
                content
            } else {
                format!("{content}\n")
            };
            (
                content.clone(),
                json!({
                    "numFiles": 0, "filenames": [], "content": content, "numLines": page.content.len(),
                    "totalLines": page.total
                }),
            )
        }
        OutputMode::Count => {
            let suffix = format!("Total: {num_matches} matches across {num_files} files");
            let formatted = if content.is_empty() {
                suffix
            } else {
                format!("{content}\n\n{suffix}")
            };
            (
                formatted,
                json!({
                    "numFiles": num_files, "filenames": [], "content": content, "numMatches": num_matches
                }),
            )
        }
    };
    if page.total == 0 {
        formatted = "no matches".into();
    } else if page.content.is_empty() && input.offset >= page.total {
        formatted = "No entries at this offset".into();
    }
    if let Some(notice) = limit_notice(page, input.offset) {
        if !formatted.ends_with('\n') {
            formatted.push('\n');
        }
        formatted.push_str(&notice);
    }
    response["mode"] = json!(input.output_mode);
    if let Some(limit) = input.head_limit.filter(|limit| *limit != 0) {
        response["appliedLimit"] = json!(limit);
    }
    if input.offset > 0 {
        response["appliedOffset"] = json!(input.offset);
    }
    ToolOutput::ok(formatted).with_response(response)
}

fn limit_notice(page: &SearchPage, offset: usize) -> Option<String> {
    if page.output_limited {
        Some(format!(
            "[stopped after {} matches at the output limit; narrow the pattern or path]\n",
            page.content.len()
        ))
    } else if page.max_limited && page.total.saturating_sub(offset) > GREP_MAX_MATCHES {
        Some(format!(
            "[stopped after {GREP_MAX_MATCHES} matches; narrow the pattern or path]\n"
        ))
    } else {
        None
    }
}

fn show_content(
    input: &GrepInput,
    regex: &regex::Regex,
    shown: &str,
    lines: Vec<&str>,
    matches: Vec<bool>,
    fragments: Vec<(usize, &str)>,
    page: &mut Collector,
) {
    let (before, after) = input.context();
    let mut context = vec![false; lines.len()];
    if before != 0 || after != 0 {
        let mut covered = 0;
        for (index, _) in matches.iter().enumerate().filter(|(_, matched)| **matched) {
            let start = index.saturating_sub(before).max(covered);
            let end = index
                .saturating_add(after)
                .saturating_add(1)
                .min(lines.len());
            context[start..end].fill(true);
            covered = end;
        }
    }
    let mut fragments = fragments.into_iter().peekable();
    let mut previous = None;
    for (index, (line, matched)) in lines.into_iter().zip(matches).enumerate() {
        if !matched && !context[index] {
            continue;
        }
        if previous.is_some_and(|previous| index > previous + 1) && (before != 0 || after != 0) {
            page.push(|| "--".to_owned());
        }
        previous = Some(index);
        let print = |line| {
            grep_line(
                shown,
                input.line_numbers.unwrap_or(true).then_some(index + 1),
                matched,
                line,
            )
        };
        if matched && input.only_matching {
            if input.multiline {
                while fragments.peek().is_some_and(|(line, _)| *line == index) {
                    let (_, part) = fragments.next().unwrap();
                    page.push(|| print(part));
                }
            } else {
                for found in regex.find_iter(line).filter(|found| !found.is_empty()) {
                    page.push(|| print(found.as_str()));
                }
            }
        } else {
            page.push(|| print(line));
        }
    }
}

fn multiline_matches<'a>(
    text: &'a str,
    regex: &regex::Regex,
    matches: &mut [bool],
    only_matching: bool,
    fragments: &mut Vec<(usize, &'a str)>,
) -> usize {
    if matches.is_empty() {
        return 0;
    }
    let starts: Vec<_> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .take(matches.len())
        .collect();
    let line_at = |index| starts.partition_point(|start| *start <= index) - 1;
    let mut count = 0;
    let mut previous = None;
    for found in regex.find_iter(text) {
        let start = line_at(found.start());
        let end = line_at(found.end().saturating_sub(1).max(found.start()));
        matches[start..=end].fill(true);
        if previous != Some(start) {
            count += 1;
            previous = Some(start);
        }
        if only_matching {
            fragments.extend(
                found
                    .as_str()
                    .lines()
                    .enumerate()
                    .filter(|(_, part)| !part.is_empty())
                    .map(|(index, part)| (start + index, part)),
            );
        }
    }
    count
}

pub(super) fn grep_line(path: &str, number: Option<usize>, matched: bool, line: &str) -> String {
    let separator = if matched { ':' } else { '-' };
    let prefix = number.map_or_else(
        || format!("{path}{separator}"),
        |n| format!("{path}{separator}{n}{separator}"),
    );
    let length = line.chars().count();
    if length > GREP_MAX_LINE_CHARS {
        let kept: String = line.chars().take(GREP_MAX_LINE_CHARS).collect();
        format!("{prefix}{kept} [line has {length} characters; read it for the rest]")
    } else {
        format!("{prefix}{line}")
    }
}
