use std::fs::Metadata;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use noa_code_core::read_path::{check_read_descriptor_path, open_read_descriptor};
use noa_code_core::{FileLineChanges, PlanUpdate, ToolOutput};
use serde_json::{Value, json};

use crate::memory::{self, MemoryDirectory};
use crate::permissions::Access;
use crate::read_state::{ChangeRead, FileStamp};
use crate::text_encoding::{Encoding, uses_crlf};
use crate::{PermissionRules, ReadState};

use super::input::ChangeInput;
use super::line_endings::new_file_uses_crlf;
use super::{FileChange, FileProposal, MAX_WRITE_ORIGINAL_BYTES, Target};
use crate::PlanDraft;
use crate::checkpoints::Checkpoint;

struct ChangeScope<'a> {
    policy: &'a FileChange,
    cwd: &'a Path,
    requested: &'a Path,
    actual: &'a Path,
    plan: Option<&'a PlanDraft>,
    memory: bool,
    review: Option<&'a FileProposal>,
    reviewed_content: Option<&'a String>,
    user_modified: bool,
    can_read_original: bool,
    checkpoint: Option<&'a Checkpoint>,
    read_state: Option<&'a ReadState>,
    directory: Option<&'a MemoryDirectory>,
}

struct CurrentFile {
    metadata: Option<Metadata>,
    stamp: Option<FileStamp>,
    generation: Option<u64>,
    changed_since_read: bool,
}

pub(super) fn install_change(
    policy: &FileChange,
    cwd: &Path,
    input: ChangeInput,
    target: Target,
    checkpoint: Option<&Checkpoint>,
    read_state: Option<&ReadState>,
    directory: Option<&MemoryDirectory>,
) -> Result<(ToolOutput, PathBuf), ToolOutput> {
    let name = input.path().to_owned();
    let notebook = matches!(input, ChangeInput::Notebook(_));
    let Target {
        requested,
        actual,
        plan,
        memory,
        memory_approved,
        review,
        ..
    } = target;
    let planning = plan.is_some();
    let reviewed_content = review.as_ref().and_then(|review| review.accepted.get());
    let user_modified = reviewed_content
        .zip(review.as_ref())
        .is_some_and(|(accepted, review)| *accepted != review.after);
    let can_read_original = planning
        || policy.rules.read_tool_access_with_hook(
            cwd,
            &requested,
            &actual,
            false,
            memory_approved,
        ) == Access::Allow;
    let scope = ChangeScope {
        policy,
        cwd,
        requested: &requested,
        actual: &actual,
        plan: plan.as_deref(),
        memory,
        review: review.as_deref(),
        reviewed_content,
        user_modified,
        can_read_original,
        checkpoint,
        read_state,
        directory,
    };
    let (content, response, changed_since_read, counts) = apply_change(&scope, input)
        .map_err(|error| ToolOutput::error(format!("{name}: {error}")))?;
    let mut output = ToolOutput::ok(format!("updated {name}"));
    output.line_changes = counts;
    if user_modified {
        output
            .content
            .push_str("\nThe user modified the proposed changes during IDE review.");
    }
    if memory
        && actual
            .file_name()
            .is_some_and(|name| name == memory::INDEX_FILE)
        && (content.len() > memory::INDEX_BYTES || content.lines().count() > memory::INDEX_LINES)
    {
        output.is_error = true;
        output.content.push_str("\nMEMORY.md was saved. Shorten it to at most 200 lines and 25 KB so all entries load next session.");
    }
    if changed_since_read {
        output.content.push_str(
            "\nThe file contains other changes made since the last read. Re-read it before making edits that depend on the surrounding content.",
        );
    }
    if let Some(response) = response {
        if notebook {
            output.content = format!(
                "{} cell {} in {name}",
                response["edit_mode"].as_str().expect("edit mode"),
                response["cell_id"].as_str().expect("cell ID")
            );
        }
        output = output.with_response(response);
    }
    if planning {
        output.plan_update = Some(Box::new(PlanUpdate::Draft(content)));
    }
    Ok((output, actual))
}

fn apply_change(
    scope: &ChangeScope,
    input: ChangeInput,
) -> io::Result<(String, Option<Value>, bool, FileLineChanges)> {
    let path = scope.actual;
    let write = matches!(input, ChangeInput::Write(_));
    let notebook = matches!(input, ChangeInput::Notebook(_));
    if let Some(plan) = scope.plan {
        plan.check_path()?;
    }
    let metadata = regular_file_metadata(path, &scope.policy.rules)?;
    let stamp = metadata.as_ref().map(FileStamp::new);
    if scope.review.is_some_and(|proposal| stamp != proposal.stamp) {
        return Err(io::Error::other(
            "File changed after IDE review. Read it and request approval again.",
        ));
    }
    let generation = scope.read_state.map(ReadState::generation);
    let changed_since_read = if let Some(state) = scope.read_state
        && let Some(stamp) = &stamp
    {
        let can_read = scope.can_read_original && !crate::notebook::is_notebook(path);
        state
            .check_change(path, stamp, can_read, matches!(input, ChangeInput::Edit(_)))
            .map_err(io::Error::other)?
            == ChangeRead::ChangedSinceRead
    } else {
        false
    };
    let (encoding, crlf, mut original) = match (scope.plan, metadata.as_ref().zip(stamp.as_ref())) {
        (Some(plan), _) if !write => {
            let text = plan.read()?;
            (Encoding::Utf8, uses_crlf(&text), Some(text))
        }
        (_, Some((metadata, stamp))) => {
            let capture =
                !write || scope.can_read_original && metadata.len() <= MAX_WRITE_ORIGINAL_BYTES;
            existing_text(path, metadata, stamp, capture)?
        }
        (None, None) => {
            let crlf = scope.review.is_none()
                && scope.can_read_original
                && new_file_uses_crlf(scope.policy, scope.cwd, scope.requested, path, &input);
            (Encoding::default(), crlf, None)
        }
        _ => (Encoding::default(), false, None),
    };
    let (mut text, mut response) = input.content(
        path,
        if write { None } else { original.take() },
        changed_since_read,
        crlf,
    )?;
    scope.amend_content(&mut text, &mut response);
    if scope.plan.is_some() && text.len() > crate::plan::MAX_PLAN_BYTES {
        return Err(io::Error::other("plan exceeds 64 KiB"));
    }
    let current = CurrentFile {
        metadata,
        stamp,
        generation,
        changed_since_read,
    };
    install_text(scope, &current, &text, encoding, write)?;
    let created = current.metadata.is_none();
    let (response, counts) =
        change_report(scope, write, notebook, created, original, &text, response);
    Ok((text, response, changed_since_read, counts))
}

fn regular_file_metadata(path: &Path, rules: &PermissionRules) -> io::Result<Option<Metadata>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Some(meta),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a regular file",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if rules.perforce_mode()
        && metadata
            .as_ref()
            .is_some_and(|file| file.permissions().mode() & 0o200 == 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "File is read-only in Perforce mode. Run `p4 edit <file>` first.",
        ));
    }
    Ok(metadata)
}

impl ChangeScope<'_> {
    fn amend_content(&self, text: &mut String, response: &mut Option<Value>) {
        if let Some(accepted) = self.reviewed_content {
            if self.user_modified
                && let Some(response) = response
            {
                let before = response["originalFile"].as_str().expect("edit original");
                let patch = crate::edit_patch::write_patch(before, accepted);
                response["oldString"] = json!(before);
                response["newString"] = json!(accepted);
                response["structuredPatch"] = json!(patch);
                response["userModified"] = json!(true);
                response["replaceAll"] = json!(false);
            }
            text.clone_from(accepted);
        }
        if self.memory
            && self.plan.is_none()
            && self
                .directory
                .is_some_and(|directory| directory.stamp_modified(text))
            && let Some(response) = response
        {
            let original = response["originalFile"].as_str().expect("edit original");
            response["structuredPatch"] =
                json!(crate::edit_patch::write_patch(original, text.as_str()));
        }
    }
}

fn install_text(
    scope: &ChangeScope,
    current: &CurrentFile,
    text: &str,
    encoding: Encoding,
    write: bool,
) -> io::Result<()> {
    let path = scope.actual;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("file has no parent directory"))?;
    if scope.memory {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        if parent.canonicalize()? != parent {
            return Err(io::Error::other(
                "memory directory changed during the write",
            ));
        }
    }
    let mode = if current.metadata.is_some() || scope.plan.is_some() || scope.memory {
        0o600
    } else {
        0o666
    };
    let mut temporary = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(mode))
        .tempfile_in(parent)?;
    if let Some(metadata) = current.metadata.as_ref() {
        temporary
            .as_file()
            .set_permissions(metadata.permissions())?;
    }
    encoding.write(&mut temporary, text)?;
    let install = || {
        if let Some(stamp) = &current.stamp
            && FileStamp::new(&std::fs::symlink_metadata(path)?) != *stamp
        {
            return Err(changed_during_edit());
        }
        let file = if current.metadata.is_some() {
            temporary.persist(path)?
        } else {
            temporary.persist_noclobber(path)?
        };
        if !current.changed_since_read
            && let Some(state) = scope.read_state
            && let Some(generation) = current.generation
            && let Ok(metadata) = file.metadata()
        {
            state.record(
                generation,
                path.to_path_buf(),
                FileStamp::new(&metadata),
                true,
            );
        }
        Ok(())
    };
    if let Some(checkpoint) = scope
        .checkpoint
        .filter(|_| scope.plan.is_none() && scope.requested == scope.actual)
    {
        checkpoint.record_change(path, write, install)?;
    } else {
        install()?;
    }
    Ok(())
}

fn change_report(
    scope: &ChangeScope,
    write: bool,
    notebook: bool,
    created: bool,
    original: Option<String>,
    text: &str,
    response: Option<Value>,
) -> (Option<Value>, FileLineChanges) {
    let planning = scope.plan.is_some();
    let mut counts = FileLineChanges::default();
    let response = if write {
        let patch = if let Some(before) = original.as_deref() {
            let (patch, changes) = crate::edit_patch::write_patch_and_counts(before, text);
            counts = changes;
            patch
        } else {
            if created {
                counts.added = text.lines().count() as u64;
            }
            Vec::new()
        };
        Some(json!({
            "type":if created {"create"} else {"update"},
            "filePath":scope.actual.to_string_lossy(),
            "content":text,
            "structuredPatch":patch,
            "originalFile":original,
        }))
    } else {
        if !planning
            && !scope.memory
            && let Some(response) = &response
        {
            counts = if notebook {
                let before = response["old_source"].as_str().unwrap_or_default();
                let after = if response["edit_mode"] == "delete" {
                    ""
                } else {
                    response["new_source"].as_str().expect("notebook source")
                };
                crate::edit_patch::count_line_changes(before, after)
            } else {
                let before = response["originalFile"].as_str().expect("edit original");
                crate::edit_patch::count_line_changes(before, text)
            };
        }
        response
    };
    if planning || scope.memory {
        counts = FileLineChanges::default();
    }
    (response, counts)
}

pub(super) fn existing_text(
    path: &Path,
    metadata: &Metadata,
    stamp: &FileStamp,
    capture: bool,
) -> io::Result<(Encoding, bool, Option<String>)> {
    let mut file = open_read_descriptor(path)?;
    check_read_descriptor_path(&file, path)?;
    if FileStamp::new(&file.metadata()?) != *stamp {
        return Err(changed_during_edit());
    }
    let mut bounded = (&mut file).take(metadata.len().saturating_add(1));
    let result = if capture {
        let mut bytes = Vec::new();
        bounded.read_to_end(&mut bytes)?;
        let (text, encoding) = Encoding::decode(bytes)?;
        (encoding, uses_crlf(&text), Some(text))
    } else {
        let (encoding, crlf) = Encoding::validate(bounded)?;
        (encoding, crlf, None)
    };
    if FileStamp::new(&file.metadata()?) != *stamp {
        return Err(changed_during_edit());
    }
    Ok(result)
}

fn changed_during_edit() -> io::Error {
    io::Error::other("File changed during the edit. Read it before retrying.")
}
