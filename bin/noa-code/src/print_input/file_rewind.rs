use std::sync::{Arc, RwLock};

use noa_code_agent::FileCheckpointRef;
use noa_code_tools::checkpoints::{FileCheckpoints, Restore};
use serde_json::{Value, json};

use super::Stream;

#[derive(Clone, Default)]
pub(crate) struct FileRewind(Arc<RwLock<Vec<FileCheckpointRef>>>);

impl FileRewind {
    pub(crate) fn new(history: Vec<FileCheckpointRef>) -> Self {
        Self(Arc::new(RwLock::new(history)))
    }

    pub(crate) fn append(&self, reference: FileCheckpointRef) {
        self.0
            .write()
            .expect("file checkpoint history")
            .push(reference);
    }

    pub(crate) fn clear(&self) {
        self.0.write().expect("file checkpoint history").clear();
    }

    fn plan(&self, store: &FileCheckpoints, uuid: &str) -> Result<Restore, String> {
        file_rewind_plan(
            store,
            &self.0.read().expect("file checkpoint history"),
            uuid,
        )
    }
}

pub(crate) fn file_rewind_plan(
    store: &FileCheckpoints,
    history: &[FileCheckpointRef],
    uuid: &str,
) -> Result<Restore, String> {
    let mut checkpoints = history.iter().filter(|reference| {
        reference
            .message_uuid
            .as_deref()
            .unwrap_or(&reference.backup)
            .eq_ignore_ascii_case(uuid)
    });
    let reference = checkpoints
        .next()
        .ok_or("No file checkpoint found for this message.")?;
    if checkpoints.next().is_some() {
        return Err("More than one file checkpoint matches this message UUID.".into());
    }
    let timeline = history
        .iter()
        .map(|entry| entry.backup.clone())
        .collect::<Vec<_>>();
    store
        .changes_since(&reference.backup, &timeline)
        .map_err(|error| error.to_string())
}

impl Stream {
    pub(crate) fn configure_file_rewind(&mut self, history: FileRewind, store: FileCheckpoints) {
        self.file_rewind = Some((history, store));
    }

    pub(super) fn rewind_files(&self, request: &Value, dry_run: bool) -> Result<Value, String> {
        let Some((history, store)) = &self.file_rewind else {
            return Err("File rewinding is not enabled.".into());
        };
        let uuid = request["user_message_id"]
            .as_str()
            .ok_or("No file checkpoint found for this message.")?;
        let plan = history.plan(store, uuid)?;
        if dry_run {
            let preview = store.preview(&plan).map_err(|error| error.to_string())?;
            let mut result = json!({"canRewind":true,"filesChanged":preview.files});
            if let Some((insertions, deletions)) = preview.line_changes {
                result["insertions"] = json!(insertions);
                result["deletions"] = json!(deletions);
            }
            Ok(result)
        } else {
            let report = store.restore(plan).map_err(|error| error.to_string())?;
            Ok(json!({"canRewind":true,"skippedLinks":report.skipped}))
        }
    }
}
