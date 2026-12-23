use std::fs;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

use super::{Editor, ImageChip};

pub(in crate::tui) fn edit_draft(draft: &str) -> io::Result<String> {
    edit_draft_with_reference(draft, None)
}

pub(super) const REFERENCE_HEADING: &str = "# Previous assistant response (reference only)";
pub(super) const DRAFT_DIVIDER: &str = "# Write your reply below";

pub(super) fn reference_buffer(reply: &str, draft: &str) -> String {
    let lines = reply.lines().count();
    let skipped = lines.saturating_sub(50);
    let mut buffer = format!("{REFERENCE_HEADING}\n");
    if skipped != 0 {
        buffer.push_str("# … (earlier output truncated)\n");
    }
    for line in reply.lines().skip(skipped) {
        buffer.push_str("# ");
        buffer.push_str(line);
        buffer.push('\n');
    }
    buffer.push_str(DRAFT_DIVIDER);
    buffer.push_str("\n\n");
    buffer.push_str(draft);
    buffer
}

pub(super) fn edited_prompt(edited: String) -> io::Result<String> {
    let text = edited.replace("\r\n", "\n");
    let divider = format!("{DRAFT_DIVIDER}\n");
    if let Some(prompt) = text.strip_prefix(&divider).or_else(|| {
        text.split_once(&format!("\n{divider}"))
            .map(|(_, prompt)| prompt)
    }) {
        return Ok(prompt.strip_prefix('\n').unwrap_or(prompt).into());
    }
    if text == DRAFT_DIVIDER || text.ends_with(&format!("\n{DRAFT_DIVIDER}")) {
        return Ok(String::new());
    }
    if text.lines().next() == Some(REFERENCE_HEADING) {
        return Err(io::Error::other(
            "Keep the reply divider or remove the reference block before saving.",
        ));
    }
    Ok(edited)
}

pub(in crate::tui) fn edit_draft_with_reference(
    draft: &str,
    reply: Option<&str>,
) -> io::Result<String> {
    struct DraftDirectory(PathBuf);

    impl Drop for DraftDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let dir = noa_code_core::internal_temp_dir().join(format!(
        "noa-code-draft-{}",
        crate::managed_sessions::random_session_id()?
    ));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let temporary = DraftDirectory(dir);
    let path = temporary.0.join("draft.txt");
    let contents = reply.map(|reply| reference_buffer(reply, draft));
    crate::sessions::write_private(&path, contents.as_deref().unwrap_or(draft))?;
    match crate::tui::open_in_editor(&path, true, "noa-code-draft")? {
        Some(status) if status.success() && contents.is_some() => {
            edited_prompt(fs::read_to_string(path)?)
        }
        Some(status) if status.success() => fs::read_to_string(path),
        Some(_) => Err(io::Error::other(
            "The draft editor did not complete successfully.",
        )),
        None => Err(io::Error::other("Set VISUAL or EDITOR to edit the draft.")),
    }
}

impl Editor {
    pub(in crate::tui) fn apply_external_edit(&mut self, edited: &str) {
        self.replace_external_text(Self::input(edited));
    }

    pub(in crate::tui) fn apply_agent_external_edit(&mut self, edited: &str) {
        self.replace_external_text(Self::normalized_input(edited, true));
    }

    fn replace_external_text(&mut self, edited: Vec<char>) {
        let mut images = Vec::new();
        for chip in &self.images {
            let label = &self.text[chip.range.clone()];
            let mut locations = edited
                .windows(label.len())
                .enumerate()
                .filter_map(|(index, text)| (text == label).then_some(index));
            if let Some(start) = locations.next()
                && locations.next().is_none()
            {
                images.push(ImageChip {
                    range: start..start + label.len(),
                    image: chip.image.clone(),
                });
            }
        }
        images.sort_by_key(|chip| chip.range.start);
        images.dedup_by(|later, earlier| later.range == earlier.range);
        self.replace(0..self.text.len(), edited, false, None);
        for chip in &images {
            self.pasted[chip.range.clone()].fill(true);
        }
        self.images = images;
    }
}
