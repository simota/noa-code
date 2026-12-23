use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};

use crate::frontmatter::rule_parts;
use crate::read_path::canonical_instruction_import;

pub struct InstructionRule {
    pub requested: PathBuf,
    pub target: PathBuf,
}

pub fn rule_files(
    directory: &Path,
    permits: impl Fn(&Path, &Path) -> bool,
) -> Vec<InstructionRule> {
    let mut files = Vec::new();
    collect_rules(directory, &permits, &mut HashSet::new(), &mut files);
    files.sort_by(|left, right| left.requested.cmp(&right.requested));
    files
}

fn collect_rules(
    requested: &Path,
    permits: &impl Fn(&Path, &Path) -> bool,
    active: &mut HashSet<PathBuf>,
    files: &mut Vec<InstructionRule>,
) {
    let Ok(target) = canonical_instruction_import(requested) else {
        return;
    };
    if !permits(requested, &target) {
        return;
    }
    if target.is_dir() {
        if !active.insert(target.clone()) {
            return;
        }
        if let Ok(entries) = target.read_dir() {
            for entry in entries.flatten() {
                collect_rules(&requested.join(entry.file_name()), permits, active, files);
            }
        }
        active.remove(&target);
    } else if requested
        .extension()
        .is_some_and(|extension| extension == "md")
        && target.is_file()
    {
        files.push(InstructionRule {
            requested: requested.to_owned(),
            target,
        });
    }
}

pub fn is_unscoped_rule(file: &mut File, limit: usize) -> io::Result<bool> {
    let mut prefix = [0; 8];
    let count = file.read(&mut prefix)?;
    file.rewind()?;
    let prefix = &prefix[..count];
    let prefix = prefix.strip_prefix(b"\xef\xbb\xbf").unwrap_or(prefix);
    if !prefix.starts_with(b"---\n") && !prefix.starts_with(b"---\r\n") {
        return Ok(true);
    }
    let mut reader = BufReader::new(file.take(limit as u64));
    let mut header = String::new();
    reader.read_line(&mut header)?;
    let mut line = String::new();
    loop {
        if reader.read_line(&mut line)? == 0 {
            return Ok(reader.get_ref().limit() != 0);
        }
        header.push_str(&line);
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Ok(rule_parts(&header).1.is_empty());
        }
        line.clear();
    }
}
