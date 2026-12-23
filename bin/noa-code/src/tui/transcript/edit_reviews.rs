use super::Transcript;
use crate::tui::safe_text;
use noa_code_core::{Block, Message};
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub(crate) struct RejectedEdits(Arc<Mutex<RejectedEditMap>>);

type RejectedEditMap = HashMap<(usize, usize), Arc<RejectedEdit>>;

pub(super) struct RejectedEdit {
    pub(super) path: String,
    pub(super) diff: String,
}

impl RejectedEdits {
    pub(crate) fn truncate(&self, before: usize) {
        self.0
            .lock()
            .expect("rejected edits")
            .retain(|&(message, _), _| message < before);
    }

    pub(super) fn get(&self, message: usize, block: usize) -> Option<Arc<RejectedEdit>> {
        self.0
            .lock()
            .expect("rejected edits")
            .get(&(message, block))
            .cloned()
    }
}

pub(crate) struct EditReviews {
    pub(super) edits: RejectedEdits,
    pub(super) fullscreen: bool,
    pub(super) pending: Mutex<HashMap<String, RejectedEdit>>,
}

tokio::task_local! {
    pub(super) static EDIT_REVIEWS: Option<EditReviews>;
}

pub(crate) async fn with_edit_reviews<T>(
    reviews: Option<EditReviews>,
    work: impl Future<Output = T>,
) -> T {
    EDIT_REVIEWS.scope(reviews, work).await
}

pub(crate) fn record_rejected_edit(id: &str, path: &Path, diff: &str) -> bool {
    EDIT_REVIEWS
        .try_with(|reviews| {
            let Some(reviews) = reviews else {
                return false;
            };
            reviews
                .pending
                .lock()
                .expect("pending edit reviews")
                .insert(
                    id.to_owned(),
                    RejectedEdit {
                        path: safe_text(&path.to_string_lossy()),
                        diff: safe_text(diff),
                    },
                );
            reviews.fullscreen
        })
        .unwrap_or(false)
}

impl EditReviews {
    pub(super) fn finish_message(&self, transcript: &Transcript, message: &Message) {
        if !Arc::ptr_eq(&self.edits.0, &transcript.rejected_edits.0) {
            return;
        }
        let mut pending = self.pending.lock().expect("pending edit reviews");
        if pending.is_empty() {
            return;
        }
        let mut recorded = self.edits.0.lock().expect("rejected edits");
        for (index, block) in message.blocks.iter().enumerate() {
            if let Block::ToolResult {
                call_id, is_error, ..
            } = block
                && let Some(edit) = pending.remove(call_id)
                && *is_error
            {
                recorded.insert((transcript.message_index, index), Arc::new(edit));
            }
        }
    }
}
