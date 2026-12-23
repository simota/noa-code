use std::sync::LazyLock;
use std::{fmt::Write, ops::Range};

use noa_code_core::FileLineChanges;
use regex::Regex;
use serde_json::{Value, json};

const CONTEXT: usize = 3;
const MAX_DIFF_WORK: usize = 4_000_000;
const MAX_WORD_TOKENS: usize = 1024;
const MAX_WORD_WORK: usize = 32_768;
static WORDS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\w+|\s+|[^\w\s]").expect("diff word expression"));

pub(crate) fn structured_patch(
    original: &str,
    updated: &str,
    needle: &str,
    replacement: &str,
    all: bool,
) -> Vec<Value> {
    if original == updated {
        return Vec::new();
    }
    let old = Lines::new(original);
    let new = Lines::new(updated);
    let mut changes = Vec::new();
    let mut cursor = (0, 0);
    let mut aligned = (0, 0);
    let matches = original
        .match_indices(needle)
        .take(if all { usize::MAX } else { 1 })
        .map(|(offset, _)| offset)
        .chain(std::iter::once(original.len()));
    for old_match in matches {
        let unchanged = &original[cursor.0..old_match];
        let new_match = cursor.1 + unchanged.len();
        let at_end = old_match == original.len();
        if let Some(block) = complete_lines(&old, &new, cursor, unchanged, at_end) {
            let start = (
                old.line_index(block.old.start),
                new.line_index(block.new.start),
            );
            push_change(&mut changes, aligned, start);
            aligned = (old.line_index(block.old.end), new.line_index(block.new.end));
        }
        if at_end {
            break;
        }
        cursor = (old_match + needle.len(), new_match + replacement.len());
    }
    push_change(&mut changes, aligned, (old.text.len(), new.text.len()));
    render(&changes, &old.text, &new.text)
}

pub(crate) fn write_patch(original: &str, updated: &str) -> Vec<Value> {
    line_diff(original, updated).map_or_else(Vec::new, |diff| diff.hunks())
}

pub fn unified_hunks(original: &str, updated: &str) -> Option<String> {
    if original == updated {
        return Some(String::new());
    }
    let mut patch = String::new();
    for hunk in line_diff(original, updated)?.hunks() {
        let range = |start: &str, lines: &str| {
            let count = hunk[lines].as_u64().expect("hunk line count");
            let start = hunk[start].as_u64().expect("hunk start");
            (start - u64::from(count == 0), count)
        };
        let (old, removed) = range("oldStart", "oldLines");
        let (new, added) = range("newStart", "newLines");
        writeln!(patch, "@@ -{old},{removed} +{new},{added} @@").expect("write to String");
        for line in hunk["lines"].as_array().expect("hunk lines") {
            patch.push_str(line.as_str().expect("hunk line"));
            patch.push('\n');
        }
    }
    Some(patch)
}

pub struct WordHighlights {
    pub removed: Vec<Vec<Range<usize>>>,
    pub added: Vec<Vec<Range<usize>>>,
}

pub fn word_highlights(old: &[&str], new: &[&str]) -> Option<WordHighlights> {
    let (old, new) = (Words::new(old)?, Words::new(new)?);
    let changes = myers_changes(&old.tokens, &new.tokens, 0, MAX_WORD_WORK)?;
    Some(WordHighlights {
        removed: old.ranges(changes.iter().map(|span| span.old.clone())),
        added: new.ranges(changes.into_iter().map(|span| span.new)),
    })
}

struct Words<'a> {
    tokens: Vec<&'a str>,
    lines: Vec<Range<usize>>,
}

impl<'a> Words<'a> {
    fn new(lines: &[&'a str]) -> Option<Self> {
        if lines.len() > MAX_WORD_TOKENS {
            return None;
        }
        let mut tokens = Vec::new();
        let mut ranges = Vec::with_capacity(lines.len());
        for line in lines {
            let start = tokens.len();
            let remaining = MAX_WORD_TOKENS - start;
            tokens.extend(
                WORDS
                    .find_iter(line)
                    .take(remaining)
                    .map(|word| word.as_str()),
            );
            if tokens.len() == MAX_WORD_TOKENS {
                return None;
            }
            ranges.push(start..tokens.len());
            tokens.push("\n");
        }
        Some(Self {
            tokens,
            lines: ranges,
        })
    }

    fn ranges(self, changes: impl Iterator<Item = Range<usize>>) -> Vec<Vec<Range<usize>>> {
        let mut changed = vec![false; self.tokens.len()];
        for range in changes {
            changed[range].fill(true);
        }
        self.lines
            .into_iter()
            .map(|range| {
                let words = &self.tokens[range.clone()];
                let flags = &changed[range];
                if !words.iter().zip(flags).any(|(word, &changed)| {
                    !changed
                        && word
                            .chars()
                            .any(|letter| letter.is_alphanumeric() || letter == '_')
                }) {
                    return Vec::new();
                }
                let mut ranges = Vec::new();
                let mut byte = 0;
                let mut start = None;
                for (word, &changed) in words.iter().zip(flags) {
                    if changed {
                        start.get_or_insert(byte);
                    } else if let Some(start) = start.take() {
                        ranges.push(start..byte);
                    }
                    byte += word.len();
                }
                if let Some(start) = start {
                    ranges.push(start..byte);
                }
                ranges
            })
            .collect()
    }
}

pub(crate) fn write_patch_and_counts(
    original: &str,
    updated: &str,
) -> (Vec<Value>, FileLineChanges) {
    match line_diff(original, updated) {
        Some(diff) => (diff.hunks(), diff.counts()),
        None => (Vec::new(), count_changed_region(original, updated)),
    }
}

pub(crate) fn count_line_changes(original: &str, updated: &str) -> FileLineChanges {
    line_diff(original, updated).map_or_else(
        || count_changed_region(original, updated),
        |diff| diff.counts(),
    )
}

struct LineDiff<'a> {
    old: Vec<&'a str>,
    new: Vec<&'a str>,
    changes: Vec<Spans>,
}

impl LineDiff<'_> {
    fn hunks(&self) -> Vec<Value> {
        render(&self.changes, &self.old, &self.new)
    }

    fn counts(&self) -> FileLineChanges {
        FileLineChanges {
            added: self
                .changes
                .iter()
                .map(|change| change.new.len() as u64)
                .sum(),
            removed: self
                .changes
                .iter()
                .map(|change| change.old.len() as u64)
                .sum(),
        }
    }
}

fn count_changed_region(original: &str, updated: &str) -> FileLineChanges {
    if original == updated {
        return FileLineChanges::default();
    }
    let prefix = original
        .split_inclusive('\n')
        .zip(updated.split_inclusive('\n'))
        .take_while(|(old, new)| old == new)
        .map(|(line, _)| line.len())
        .sum::<usize>();
    let original = &original[prefix..];
    let updated = &updated[prefix..];
    let suffix = original
        .split_inclusive('\n')
        .rev()
        .zip(updated.split_inclusive('\n').rev())
        .take_while(|(old, new)| old == new)
        .count();
    FileLineChanges {
        added: (updated.split_inclusive('\n').count() - suffix) as u64,
        removed: (original.split_inclusive('\n').count() - suffix) as u64,
    }
}

fn line_diff<'a>(original: &'a str, updated: &'a str) -> Option<LineDiff<'a>> {
    if original == updated {
        return None;
    }
    let old: Vec<_> = original
        .split_inclusive('\n')
        .take(MAX_DIFF_WORK + 1)
        .collect();
    let remaining = (MAX_DIFF_WORK + 1).saturating_sub(old.len());
    let new: Vec<_> = updated.split_inclusive('\n').take(remaining).collect();
    if old.len() + new.len() > MAX_DIFF_WORK {
        return None;
    }
    let prefix = old
        .iter()
        .zip(&new)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];
    let changes = if old_middle.is_empty() || new_middle.is_empty() {
        vec![Spans {
            old: prefix..old.len() - suffix,
            new: prefix..new.len() - suffix,
        }]
    } else {
        myers_changes(old_middle, new_middle, prefix, MAX_DIFF_WORK)?
    };
    Some(LineDiff { old, new, changes })
}

fn myers_changes(
    old: &[&str],
    new: &[&str],
    prefix: usize,
    mut remaining: usize,
) -> Option<Vec<Spans>> {
    let mut trace: Vec<Vec<usize>> = Vec::new();
    for distance in 0..=old.len() + new.len() {
        let mut row = Vec::with_capacity(distance + 1);
        for index in 0..=distance {
            remaining = remaining.checked_sub(1)?;
            let mut x = trace.last().map_or(0, |previous| {
                let (x, deletion) = predecessor(previous, index);
                x + usize::from(deletion)
            });
            let mut y = x + distance - 2 * index;
            while x < old.len() && y < new.len() && old[x] == new[y] {
                remaining = remaining.checked_sub(1)?;
                x += 1;
                y += 1;
            }
            if x == old.len() && y == new.len() {
                return Some(backtrack(&trace, x, y, prefix));
            }
            row.push(x);
        }
        trace.push(row);
    }
    unreachable!("deleting and re-inserting every line is a valid edit")
}

fn predecessor(row: &[usize], index: usize) -> (usize, bool) {
    if index == 0 || index < row.len() && row[index - 1] < row[index] {
        (row[index], false)
    } else {
        (row[index - 1], true)
    }
}

fn backtrack(trace: &[Vec<usize>], mut x: usize, mut y: usize, prefix: usize) -> Vec<Spans> {
    let mut changes: Vec<Spans> = Vec::new();
    for row in trace.iter().rev() {
        let index = (x + row.len() - y) / 2;
        let (prior_x, deletion) = predecessor(row, index);
        let end_x = prior_x + usize::from(deletion);
        let end_y = y - (x - end_x);
        let prior_y = end_y - usize::from(!deletion);
        if let Some(last) = changes.last_mut()
            && (last.old.start, last.new.start) == (prefix + end_x, prefix + end_y)
        {
            last.old.start = prefix + prior_x;
            last.new.start = prefix + prior_y;
        } else {
            changes.push(Spans {
                old: prefix + prior_x..prefix + end_x,
                new: prefix + prior_y..prefix + end_y,
            });
        }
        (x, y) = (prior_x, prior_y);
    }
    changes.reverse();
    changes
}

fn render(changes: &[Spans], old: &[&str], new: &[&str]) -> Vec<Value> {
    changes
        .chunk_by(|first, second| second.old.start - first.old.end <= 2 * CONTEXT)
        .map(|group| hunk(group, old, new))
        .collect()
}

struct Lines<'a> {
    offsets: Vec<usize>,
    text: Vec<&'a str>,
}

impl<'a> Lines<'a> {
    fn new(source: &'a str) -> Self {
        let text: Vec<_> = source.split_inclusive('\n').collect();
        let offsets = std::iter::once(0)
            .chain(text.iter().scan(0, |offset, line| {
                *offset += line.len();
                Some(*offset)
            }))
            .collect();
        Self { offsets, text }
    }

    fn line_index(&self, offset: usize) -> usize {
        self.offsets
            .binary_search(&offset)
            .expect("aligned file line")
    }
}

struct Spans {
    old: Range<usize>,
    new: Range<usize>,
}

fn complete_lines(
    old: &Lines<'_>,
    new: &Lines<'_>,
    (old_offset, new_offset): (usize, usize),
    unchanged: &str,
    at_end: bool,
) -> Option<Spans> {
    let start = if old.offsets.binary_search(&old_offset).is_ok()
        && new.offsets.binary_search(&new_offset).is_ok()
    {
        0
    } else {
        unchanged.find('\n')? + 1
    };
    let end = if at_end {
        unchanged.len()
    } else {
        unchanged.rfind('\n')? + 1
    };
    (start < end).then(|| Spans {
        old: old_offset + start..old_offset + end,
        new: new_offset + start..new_offset + end,
    })
}

fn push_change(changes: &mut Vec<Spans>, start: (usize, usize), end: (usize, usize)) {
    if start != end {
        changes.push(Spans {
            old: start.0..end.0,
            new: start.1..end.1,
        });
    }
}

fn hunk(changes: &[Spans], old: &[&str], new: &[&str]) -> Value {
    let first = &changes[0];
    let last = changes.last().expect("nonempty edit hunk");
    let old_start = first.old.start.saturating_sub(CONTEXT);
    let new_start = first.new.start.saturating_sub(CONTEXT);
    let old_end = (last.old.end + CONTEXT).min(old.len());
    let new_end = (last.new.end + CONTEXT).min(new.len());
    let mut lines = Vec::new();
    let mut cursor = old_start;
    for change in changes {
        append(&mut lines, ' ', &old[cursor..change.old.start]);
        append(&mut lines, '-', &old[change.old.clone()]);
        append(&mut lines, '+', &new[change.new.clone()]);
        cursor = change.old.end;
    }
    append(&mut lines, ' ', &old[cursor..old_end]);
    json!({
        "oldStart":old_start + 1, "oldLines":old_end - old_start,
        "newStart":new_start + 1, "newLines":new_end - new_start, "lines":lines,
    })
}

fn append(lines: &mut Vec<String>, prefix: char, source: &[&str]) {
    for line in source {
        let body = line.strip_suffix('\n');
        lines.push(format!("{prefix}{}", body.unwrap_or(line)));
        if body.is_none() {
            lines.push("\\ No newline at end of file".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_highlights_align_after_inserted_lines_and_follow_unicode_boundaries() {
        let old = ["let café = rouge + guide + bleu;"];
        let new = ["isolated comment", "let café = 黄 + guide + grün;"];
        let highlights = word_highlights(&old, &new).unwrap();
        let words = |line: &str, ranges: &[Range<usize>]| {
            ranges
                .iter()
                .map(|range| line[range.clone()].to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(words(old[0], &highlights.removed[0]), ["rouge", "bleu"]);
        assert!(highlights.added[0].is_empty());
        assert_eq!(words(new[1], &highlights.added[1]), ["黄", "grün"]);
    }

    #[test]
    fn word_highlights_bound_token_count_and_edit_distance() {
        let many_words = "alpha ".repeat(MAX_WORD_TOKENS);
        assert!(word_highlights(&[&many_words], &["beta"]).is_none());
        let old = "alpha ".repeat(180);
        let new = "beta+".repeat(180);
        assert!(word_highlights(&[&old], &[&new]).is_none());
    }

    #[test]
    fn patch_separates_distant_matches_and_retains_context_and_final_line_endings() {
        let middle = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
        let original = format!("start\nold\n{middle}old");
        let updated = original.replace("old", "new");
        let patch = structured_patch(&original, &updated, "old", "new", true);
        assert_eq!(
            patch,
            [
                json!({"oldStart":1,"oldLines":5,"newStart":1,"newLines":5,
                "lines":[" start","-old","+new"," one"," two"," three"]}),
                json!({"oldStart":8,"oldLines":4,"newStart":8,"newLines":4,
                "lines":[" six"," seven"," eight","-old","\\ No newline at end of file","+new","\\ No newline at end of file"]}),
            ]
        );
    }

    #[test]
    fn patch_tracks_changed_line_counts_when_replacements_join_or_remove_lines() {
        for (original, needle, replacement, expected) in [
            (
                "top\nleft\nright\nend\n",
                "left\n",
                "joined ",
                json!({
                    "oldStart":1,"oldLines":4,"newStart":1,"newLines":3,
                    "lines":[" top","-left","-right","+joined right"," end"]
                }),
            ),
            (
                "delete\n",
                "delete\n",
                "",
                json!({
                    "oldStart":1,"oldLines":1,"newStart":1,"newLines":0,"lines":["-delete"]
                }),
            ),
            (
                "before\na b\na b\nafter\n",
                "a b",
                "a\nb",
                json!({
                    "oldStart":1,"oldLines":4,"newStart":1,"newLines":6,
                    "lines":[" before","-a b","-a b","+a","+b","+a","+b"," after"]
                }),
            ),
        ] {
            let updated = original.replace(needle, replacement);
            assert_eq!(
                structured_patch(original, &updated, needle, replacement, true),
                [expected]
            );
        }
    }

    #[test]
    fn large_rewrites_keep_line_counts_when_the_patch_reaches_its_work_limit() {
        let original = format!("start\n{}end\n", "old\n".repeat(3_000));
        let updated = format!("start\n{}end\n", "new\n".repeat(3_001));
        let (patch, changes) = write_patch_and_counts(&original, &updated);
        assert!(patch.is_empty());
        assert_eq!(
            changes,
            FileLineChanges {
                added: 3_001,
                removed: 3_000
            }
        );
    }

    #[test]
    fn write_patches_reconstruct_overwrites_of_repeated_and_reordered_lines() {
        let mut documents = vec![String::new()];
        for line_count in 1..=4 {
            for pattern in 0..(1 << line_count) {
                let lines: String = (0..line_count)
                    .map(|index| {
                        if pattern & (1 << index) == 0 {
                            "a\n"
                        } else {
                            "b\n"
                        }
                    })
                    .collect();
                documents.push(lines);
            }
        }
        for original in &documents {
            let old: Vec<_> = original.split_inclusive('\n').collect();
            for updated in &documents {
                let mut reconstructed = String::new();
                let mut cursor = 0;
                for hunk in write_patch(original, updated) {
                    let old_start = hunk["oldStart"].as_u64().unwrap() as usize - 1;
                    reconstructed.extend(old[cursor..old_start].iter().copied());
                    let new_start = reconstructed.lines().count();
                    assert_eq!(hunk["newStart"], new_start + 1);
                    cursor = old_start;
                    for entry in hunk["lines"].as_array().unwrap() {
                        let (operation, line) = entry.as_str().unwrap().split_at(1);
                        if operation != "+" {
                            assert_eq!(old[cursor].strip_suffix('\n').unwrap(), line);
                            cursor += 1;
                        }
                        if operation != "-" {
                            reconstructed.push_str(line);
                            reconstructed.push('\n');
                        }
                    }
                    assert_eq!(hunk["oldLines"], cursor - old_start);
                    assert_eq!(hunk["newLines"], reconstructed.lines().count() - new_start);
                }
                reconstructed.extend(old[cursor..].iter().copied());
                assert_eq!(&reconstructed, updated, "original: {original:?}");
            }
        }
    }
}
