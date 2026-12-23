use std::collections::{BTreeMap, btree_map::Entry};
use std::io;
use std::ops::{Range, RangeInclusive};
use std::path::{Path, PathBuf};

use noa_code_core::instruction_markdown::{InstructionMarkdown, InstructionMemory};

use super::{Repair, RepairChange, label, read_instruction_contents};
use crate::{settings, worktree};

pub(crate) fn instruction_repairs(
    directories: &settings::DirectorySettings,
    roots: &[PathBuf],
    allows_update: impl Fn(&Path) -> bool,
) -> Vec<Repair> {
    let Some(loader) = directories.instructions() else {
        return Vec::new();
    };
    let Ok((primary, additional)) = loader.diagnostic_instructions(roots) else {
        return Vec::new();
    };
    let mut shared = BTreeMap::new();
    let mut personal = BTreeMap::new();
    for prompt in [primary, additional] {
        for document in prompt.documents {
            let path = &document.file;
            let guides = match (
                document.direct_memory,
                path.file_name().and_then(|name| name.to_str()),
            ) {
                (Some(InstructionMemory::Project), Some("CLAUDE.md")) => &mut shared,
                (Some(InstructionMemory::Local), Some("CLAUDE.local.md"))
                    if allows_update(path) =>
                {
                    &mut personal
                }
                _ => continue,
            };
            if loader.permits(path)
                && let Ok(contents) = read_instruction_contents(path)
                && InstructionMarkdown::parse(&contents).body == prompt.text[document.body.clone()]
            {
                guides.entry(path.clone()).or_insert(contents);
            }
        }
    }
    personal
        .into_iter()
        .filter_map(|(path, contents)| {
            let directory = path.parent()?;
            if settings::read_personal_file(&path, directory).ok()?? != contents.as_bytes() {
                return None;
            }
            let repair = propose(directory, contents, &shared)?;
            Some(Repair {
                path,
                change: RepairChange::InstructionDuplicates(repair),
            })
        })
        .collect()
}

pub(super) struct InstructionRepair {
    expected: String,
    replacement: String,
    references: Vec<Reference>,
}

struct Reference {
    path: PathBuf,
    contents: String,
    matches: Vec<(RangeInclusive<usize>, RangeInclusive<usize>)>,
}

impl InstructionRepair {
    pub(super) fn references_allowed(&self, loader: &settings::InstructionSettings) -> bool {
        self.references
            .iter()
            .all(|reference| loader.permits(&reference.path))
    }

    pub(super) fn proposal(&self, path: &Path) -> String {
        let directory = path.parent().expect("instruction directory");
        let evidence = self
            .references
            .iter()
            .map(|reference| {
                let locations = reference
                    .matches
                    .iter()
                    .map(|(local, shared)| {
                        format!("{} matches {}", line_label(local), line_label(shared))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let peer = label(
                    reference
                        .path
                        .strip_prefix(directory)
                        .unwrap_or(&reference.path),
                );
                format!("{peer} ({locations})")
            })
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "Remove duplicated instruction lines from {}. Matching shared lines in {evidence}",
            label(path)
        )
    }

    pub(super) fn apply(&self, path: &Path) -> io::Result<()> {
        let directory = path.parent().expect("instruction directory");
        settings::repair_instruction_file(path, &self.expected, &self.replacement, || {
            for reference in &self.references {
                if !committed(directory, &reference.path)
                    || read_instruction_contents(&reference.path)? != reference.contents
                {
                    return Err(io::Error::other(format!(
                        "{} changed after the repair was proposed",
                        label(&reference.path)
                    )));
                }
            }
            Ok(())
        })
    }
}

fn committed(directory: &Path, path: &Path) -> bool {
    let name = path
        .strip_prefix(directory)
        .expect("shared instruction path");
    worktree::git(directory)
        .args(["ls-tree", "HEAD", "--"])
        .arg(name)
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && (output.stdout.starts_with(b"100644 blob ")
                    || output.stdout.starts_with(b"100755 blob "))
        })
}

fn line_label(lines: &RangeInclusive<usize>) -> String {
    if lines.start() == lines.end() {
        lines.start().to_string()
    } else {
        format!("{}-{}", lines.start(), lines.end())
    }
}

fn propose(
    directory: &Path,
    expected: String,
    shared: &BTreeMap<PathBuf, String>,
) -> Option<InstructionRepair> {
    let local = repairable_blocks(&expected);
    let mut removals = BTreeMap::new();
    let mut references = Vec::new();
    for name in ["CLAUDE.md", ".claude/CLAUDE.md"] {
        let path = directory.join(name);
        let Some(contents) = shared.get(&path) else {
            continue;
        };
        if !committed(directory, &path) {
            continue;
        }
        let shared: BTreeMap<_, _> = repairable_blocks(contents)
            .into_iter()
            .map(|block| (block.key, block.lines))
            .collect();
        let matches = local
            .iter()
            .filter_map(|block| {
                let lines = shared.get(&block.key)?;
                let Entry::Vacant(entry) = removals.entry(block.bytes.start) else {
                    return None;
                };
                entry.insert(block.bytes.end);
                Some((block.lines.clone(), lines.clone()))
            })
            .collect::<Vec<_>>();
        if !matches.is_empty() {
            references.push(Reference {
                path,
                contents: contents.clone(),
                matches,
            });
        }
    }
    if references.is_empty() {
        return None;
    }
    let mut replacement = String::with_capacity(expected.len());
    let mut offset = 0;
    for (start, end) in removals {
        replacement.push_str(&expected[offset..start]);
        offset = end;
    }
    replacement.push_str(&expected[offset..]);
    Some(InstructionRepair {
        expected,
        replacement,
        references,
    })
}

struct Block<'a> {
    key: BlockKey<'a>,
    bytes: Range<usize>,
    lines: RangeInclusive<usize>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct BlockKey<'a> {
    headings: Vec<(usize, &'a str)>,
    text: Vec<&'a str>,
}

impl<'a> Block<'a> {
    fn from_lines(lines: &[SourceLine<'a>], headings: &[(usize, &'a str)]) -> Self {
        let first = &lines[0];
        let last = &lines[lines.len() - 1];
        Self {
            key: BlockKey {
                headings: headings.to_vec(),
                text: lines.iter().map(|line| line.text).collect(),
            },
            bytes: first.bytes.start..last.bytes.end,
            lines: first.number..=last.number,
        }
    }
}

struct SourceLine<'a> {
    text: &'a str,
    bytes: Range<usize>,
    number: usize,
    visible: bool,
}

fn repairable_blocks(contents: &str) -> Vec<Block<'_>> {
    let (markdown, indexed) = InstructionMarkdown::parse_indexed(contents);
    let body = contents.trim_start_matches('\u{feff}');
    if body.lines().next().is_some_and(|line| line.trim() == "---") {
        return Vec::new();
    }
    let mut visible = indexed
        .into_iter()
        .filter(|line| !line.fenced)
        .map(|line| line.number)
        .peekable();
    let mut offset = contents.len() - body.len();
    let lines = body
        .split_inclusive('\n')
        .enumerate()
        .map(|(index, raw)| {
            let number = index + 1;
            let text = raw.strip_suffix('\n').unwrap_or(raw);
            let text = text.strip_suffix('\r').unwrap_or(text);
            let bytes = offset..offset + raw.len();
            offset = bytes.end;
            let visible = visible.next_if_eq(&number).is_some();
            SourceLine {
                text,
                bytes,
                number,
                visible,
            }
        })
        .collect::<Vec<_>>();
    if markdown.body.contains("<!--")
        || lines
            .iter()
            .any(|line| line.visible && line.text.trim_start().starts_with('<'))
    {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let mut headings = Vec::<(usize, &str)>::new();
    for group in lines.split(|line| line.text.trim().is_empty()) {
        let mut start = 0;
        let mut uninterrupted = true;
        for (index, line) in group.iter().enumerate() {
            if !line.visible {
                uninterrupted = false;
                continue;
            }
            let heading = heading_level(line.text).map(|level| (level, line.text.trim()));
            let setext = (start < index && uninterrupted)
                .then(|| {
                    let marker = unindented(line.text)?.trim_end();
                    let level = match marker.as_bytes().first() {
                        Some(b'=') if marker.bytes().all(|ch| ch == b'=') => 1,
                        Some(b'-') if marker.bytes().all(|ch| ch == b'-') => 2,
                        _ => return None,
                    };
                    let name = &contents[group[start].bytes.start..line.bytes.start];
                    Some((level, name.trim_end()))
                })
                .flatten();
            if let Some((level, title)) = heading.or(setext) {
                headings.retain(|&(parent, _)| parent < level);
                headings.push((level, title));
                start = index + 1;
                uninterrupted = true;
            }
        }
        let group = &group[start..];
        if group.is_empty() || group.iter().any(|line| !line.visible) {
            continue;
        }
        if group.iter().all(|line| plain(line.text)) {
            blocks.push(Block::from_lines(group, &headings));
        } else if group
            .iter()
            .all(|line| bullet(line.text).is_some_and(plain))
        {
            blocks.extend(
                group
                    .iter()
                    .map(|line| Block::from_lines(std::slice::from_ref(line), &headings)),
            );
        }
    }
    blocks
}

fn unindented(line: &str) -> Option<&str> {
    let trimmed = line.trim_start_matches(' ');
    (line.len() - trimmed.len() <= 3).then_some(trimmed)
}

fn heading_level(line: &str) -> Option<usize> {
    let trimmed = unindented(line)?;
    let rest = trimmed.trim_start_matches('#');
    let level = trimmed.len() - rest.len();
    ((1..=6).contains(&level) && (rest.is_empty() || rest.starts_with([' ', '\t'])))
        .then_some(level)
}

fn bullet(line: &str) -> Option<&str> {
    ["- ", "* ", "+ "]
        .into_iter()
        .find_map(|prefix| line.strip_prefix(prefix))
}

fn plain(line: &str) -> bool {
    line.chars()
        .next()
        .is_some_and(|ch| ch.is_alphabetic() || ch == '`')
        && !line.contains(['[', '\\', '\r', '\t'])
        && !InstructionMarkdown::parse(line).has_imports()
}
