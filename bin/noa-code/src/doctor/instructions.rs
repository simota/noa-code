use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use noa_code_agent::InstructionDocument;
use noa_code_core::instruction_markdown::{InstructionLine, InstructionMarkdown};
use noa_code_core::read_path::open_canonical_regular_file;

use super::label;
use crate::{settings, tui};

pub(crate) fn instruction_report(
    cwd: &Path,
    directories: &settings::DirectorySettings,
    roots: &[PathBuf],
) -> String {
    let mut report = vec!["Instruction file duplication".to_owned()];
    let Some(loader) = directories.instructions() else {
        report.push("No instruction files are configured.".into());
        return report.join("\n");
    };
    let (primary, additional) = match loader.diagnostic_instructions(roots) {
        Ok(instructions) => instructions,
        Err(error) => {
            report.push(format!(
                "Cannot inspect instruction files: {}",
                tui::safe_text(&error)
            ));
            return report.join("\n");
        }
    };
    if !directories.instruction_snapshot_matches(&primary.text, &additional.text) {
        report.push("The active instruction snapshot differs from the selected files on disk. This report uses the current files.".into());
    }
    let mut blocks = BTreeMap::<String, Vec<InstructionLocation>>::new();
    let mut inspected = BTreeSet::new();
    let mut skipped = Vec::new();
    for prompt in [primary, additional] {
        for document in prompt.documents {
            if !loader.permits(&document.file) {
                continue;
            }
            let Some(entries) =
                read_instruction_blocks(&document, &prompt.text[document.body.clone()])
            else {
                skipped.push(document.file);
                continue;
            };
            inspected.insert(document.file.clone());
            for (text, first, last) in entries {
                blocks.entry(text).or_default().push(InstructionLocation {
                    path: document.file.clone(),
                    first,
                    last,
                });
            }
        }
    }
    let mut duplicates = Vec::new();
    for mut matches in blocks.into_values() {
        matches.sort();
        matches.dedup();
        if matches
            .first()
            .zip(matches.last())
            .is_some_and(|(first, last)| first.path != last.path)
        {
            duplicates.push(matches);
        }
    }
    duplicates.sort();
    let inspected = inspected.len();
    if inspected == 0 && skipped.is_empty() {
        report.push("No instruction files are selected.".into());
    } else if duplicates.is_empty() {
        report.push(format!(
            "No repeated instruction blocks across {inspected} inspected files."
        ));
    } else {
        report.push(format!(
            "Repeated instruction blocks: {} across {inspected} inspected files",
            duplicates.len()
        ));
        report.extend(duplicates.into_iter().map(|matches| {
            let locations = matches
                .iter()
                .map(|entry| entry.label(cwd))
                .collect::<Vec<_>>();
            format!("  {}", locations.join(" · "))
        }));
    }
    if !skipped.is_empty() {
        skipped.sort();
        skipped.dedup();
        for file in skipped {
            report.push(format!("  Could not recheck {}", label(&file)));
        }
    }
    report.join("\n")
}

#[derive(PartialOrd, Ord, PartialEq, Eq)]
struct InstructionLocation {
    path: PathBuf,
    first: usize,
    last: usize,
}

impl InstructionLocation {
    fn label(&self, cwd: &Path) -> String {
        let path = label(self.path.strip_prefix(cwd).unwrap_or(&self.path));
        if self.first == self.last {
            format!("{path}:{}", self.first)
        } else {
            format!("{path}:{}-{}", self.first, self.last)
        }
    }
}

fn read_instruction_blocks(
    document: &InstructionDocument,
    loaded: &str,
) -> Option<Vec<(String, usize, usize)>> {
    let contents = read_instruction_contents(&document.file).ok()?;
    let body = if document.rule {
        let (body, paths) = noa_code_core::frontmatter::rule_parts(&contents);
        if !paths.is_empty() {
            return None;
        }
        body
    } else {
        contents.as_str()
    };
    let prefix_lines = contents.as_bytes()[..contents.len() - body.len()]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count();
    let (markdown, lines) = InstructionMarkdown::parse_indexed(body);
    (markdown.body == loaded).then(|| instruction_blocks(&markdown.body, lines, prefix_lines))
}

pub(super) fn read_instruction_contents(path: &Path) -> io::Result<String> {
    let mut contents = String::new();
    open_canonical_regular_file(path)?
        .take(settings::MAX_BYTES as u64 + 1)
        .read_to_string(&mut contents)?;
    if contents.len() > settings::MAX_BYTES {
        return Err(io::Error::other("instruction file exceeds the size limit"));
    }
    Ok(contents)
}

fn instruction_blocks(
    body: &str,
    lines: Vec<InstructionLine>,
    offset: usize,
) -> Vec<(String, usize, usize)> {
    let mut blocks = Vec::new();
    let mut pending = String::new();
    let mut first = 0;
    let mut last = 0;
    for (line, source) in body.lines().zip(lines) {
        let text = line.trim();
        let number = source.number + offset;
        let heading = text.starts_with('#')
            && (text.trim_start_matches('#').is_empty()
                || text
                    .trim_start_matches('#')
                    .starts_with(char::is_whitespace));
        let separator = text.len() >= 3
            && ['-', '*', '_', '=']
                .into_iter()
                .any(|marker| text.chars().all(|ch| ch == marker));
        let skip = text.is_empty()
            || source.fenced
            || heading
            || separator
            || text.starts_with('>')
            || line.starts_with('\t')
            || line.starts_with("    ");
        let item = ["- ", "* ", "+ "]
            .into_iter()
            .find_map(|prefix| text.strip_prefix(prefix))
            .unwrap_or(text);
        if separator && (text.starts_with('=') || text.starts_with('-')) && number == last + 1 {
            pending.clear();
        }
        if skip || item != text {
            if !pending.is_empty() && !InstructionMarkdown::parse(&pending).has_imports() {
                blocks.push((std::mem::take(&mut pending), first, last));
            } else {
                pending.clear();
            }
        }
        if skip {
            continue;
        }
        if pending.is_empty() {
            first = number;
        } else {
            pending.push(' ');
        }
        pending.push_str(item.trim());
        last = number;
    }
    if !pending.is_empty() && !InstructionMarkdown::parse(&pending).has_imports() {
        blocks.push((pending, first, last));
    }
    blocks
}
