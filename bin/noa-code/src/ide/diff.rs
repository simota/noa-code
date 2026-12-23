use std::fs;
use std::io::Read;
use std::path::Path;

use noa_code_tools::{FileProposal, MAX_FILE_REVIEW_BYTES};
use serde_json::{Value, json};

use super::{CLOSE_TAB, OPEN_DIFF, Session, wire};
use crate::tui;

impl Session {
    fn diff_connection(&self) -> Option<(wire::EditorChannel, bool, String)> {
        let active = self.active.read().expect("IDE connection");
        let connected = active.as_ref().filter(|connected| connected.open_diff)?;
        self.rules.permits_mcp_tool(OPEN_DIFF).then_some(())?;
        Some((
            connected.state.channel()?,
            connected.close_tab && self.rules.permits_mcp_tool(CLOSE_TAB),
            connected.name.clone(),
        ))
    }

    pub(crate) fn can_review_diff(&self) -> bool {
        self.diff_connection().is_some()
    }

    pub(crate) async fn review_diff(
        &self,
        proposal: &FileProposal,
        cwd: &Path,
    ) -> Option<Result<String, String>> {
        let (channel, close_tab, editor) = self.diff_connection()?;
        if !proposal.is_current(&self.rules, cwd) {
            return None;
        }
        let staging = noa_code_tools::tempdir().ok()?;
        let filename = proposal.path.file_name()?;
        let before_dir = staging.path().join("before");
        let after_dir = staging.path().join("after");
        fs::create_dir(&before_dir).ok()?;
        fs::create_dir(&after_dir).ok()?;
        let before = before_dir.join(filename);
        let after = after_dir.join(filename);
        crate::sessions::write_private(&before, &proposal.before).ok()?;
        crate::sessions::write_private(&after, &proposal.after).ok()?;
        let revision = staging.path().file_name()?.to_str()?;
        let tab = format!(
            "noa-code · {} · {revision}",
            tui::safe_text(&filename.to_string_lossy())
        );
        let diff = channel
            .open(
                revision,
                json!({
                    "old_file_path":before.to_str()?,
                    "new_file_path":after.to_str()?,
                    "new_file_contents":proposal.after,
                    "tab_name":tab,
                }),
                tab,
                close_tab,
            )
            .await?;
        eprintln!(
            "Review the proposed changes in {}. Press Ctrl+C to cancel.",
            tui::safe_text(&editor)
        );
        let decision = diff.decision().await?;
        diff_decision(&decision, &after)
    }
}

fn diff_decision(decision: &Value, staged: &Path) -> Option<Result<String, String>> {
    let text = |index: usize| {
        let block = &decision["result"]["content"][index];
        (block["type"] == "text")
            .then(|| block["text"].as_str())
            .flatten()
    };
    if decision["result"]["isError"] == true {
        return None;
    }
    match text(0)? {
        "DIFF_REJECTED" | "TAB_CLOSED" => Some(Err(
            "The user declined the proposed changes in the IDE.".into(),
        )),
        "FILE_SAVED" => {
            let content = if let Some(content) = text(1) {
                content.to_owned()
            } else {
                use noa_code_core::read_path::{check_read_descriptor_path, open_read_descriptor};
                let file = open_read_descriptor(staged).ok()?;
                check_read_descriptor_path(&file, staged).ok()?;
                let mut content = String::new();
                file.take(MAX_FILE_REVIEW_BYTES + 1)
                    .read_to_string(&mut content)
                    .ok()?;
                content
            };
            Some(if content.len() as u64 <= MAX_FILE_REVIEW_BYTES {
                Ok(content)
            } else {
                Err("The approved IDE edit exceeds the diff size limit.".into())
            })
        }
        _ => None,
    }
}
