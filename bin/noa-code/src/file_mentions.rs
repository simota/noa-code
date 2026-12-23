use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use noa_code_agent::{ContextCompaction, FileInstructionLookup, has_file_instruction};
use noa_code_core::{Block, Message};
use noa_code_tools::PermissionRules;
use noa_code_tools::file_mentions::Attachment;

use crate::tui::Task;

pub async fn attach(
    task: &mut Task,
    cwd: &Path,
    rules: &PermissionRules,
    launch_roots: &[(PathBuf, PathBuf)],
    (history, compaction): (&[Message], Option<&ContextCompaction>),
    instructions: Option<&FileInstructionLookup>,
    disabled: bool,
) {
    if task.scheduled.is_some() || task.shell_command().is_some() {
        return;
    }
    let mut attachments = Vec::new();
    let mut seen = BTreeSet::new();
    let mut added_instructions = BTreeSet::new();
    let active_history = std::cell::OnceCell::new();
    for (path, quoted) in noa_code_tools::file_mentions::references(task.attachment_text()) {
        if !seen.insert(path.clone()) {
            continue;
        }
        if disabled {
            attachments.push(Block::ModelContext(
                "Local @file mentions specify paths only. Use the file tools to read them if needed."
                    .into(),
            ));
            break;
        }
        let mut loaded =
            noa_code_tools::file_mentions::load(cwd, Path::new(&path), rules, launch_roots).await;
        if loaded.is_none() && !quoted {
            let trimmed = path.trim_end_matches(['.', ',', ')', ']', '}', '!', '?', ';']);
            if trimmed != path && !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                loaded = noa_code_tools::file_mentions::load(
                    cwd,
                    Path::new(trimmed),
                    rules,
                    launch_roots,
                )
                .await;
            }
        }
        if let Some((path, attachment)) = loaded {
            if let Some(lookup) = instructions {
                let history = active_history.get_or_init(|| {
                    compaction.map_or_else(
                        || std::borrow::Cow::Borrowed(history),
                        |compaction| compaction.project(history, None),
                    )
                });
                attachments.extend(
                    lookup(&path)
                        .into_iter()
                        .filter(|instruction| !has_file_instruction(history, &instruction.text))
                        .filter(|instruction| added_instructions.insert(instruction.text.clone()))
                        .map(|instruction| Block::ModelContext(instruction.deliver())),
                );
            }
            let display = path.strip_prefix(cwd).unwrap_or(&path).display();
            match attachment {
                Attachment::Lines {
                    first,
                    last,
                    contents,
                } => {
                    attachments.push(Block::Text(format!(
                        "Attached file {display} (lines {first}-{last})\n{contents}"
                    )));
                }
                Attachment::Directory(entries) => attachments.push(Block::Text(format!(
                    "Directory listing for {display}\n{entries}"
                ))),
                Attachment::File(Block::Text(contents)) => {
                    attachments.push(Block::Text(format!("Attached file {display}\n{contents}")))
                }
                Attachment::File(block) => {
                    attachments.extend([Block::Text(format!("Attached file {display}")), block])
                }
            }
        }
    }
    task.attach_resources(attachments);
}
