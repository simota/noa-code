use std::io;
use std::sync::Arc;

use noa_code_core::Message;

use super::{Checkpoint, JournalToolBatch, Record, advisor_pairing_record};
use crate::{
    ContextCompaction, SessionJournal, compaction::ContextSummary,
    session::validate_partial_compaction,
};

impl SessionJournal {
    pub fn record_advisor_pairing_rejection(&mut self) -> io::Result<()> {
        if !self.context.advisor_pairing_rejected {
            self.record(Record::AdvisorPairingRejected, || {
                advisor_pairing_record(true)
            })?;
            self.context.advisor_pairing_rejected = true;
        }
        Ok(())
    }

    pub fn compact(&mut self, after: usize, summary: String) -> io::Result<()> {
        let range = 0..after;
        if self
            .compaction()
            .is_some_and(|previous| !previous.has_new_messages(&range))
        {
            return Err(io::Error::other("no new messages to compact"));
        }
        self.add_summary(ContextSummary::new(range, summary, None)?)
    }

    pub fn validate_partial_compaction(
        &self,
        messages: &[Message],
        range: &std::ops::Range<usize>,
    ) -> io::Result<()> {
        validate_partial_compaction(messages, self.compaction(), range)
    }

    pub fn summarize(
        &mut self,
        messages: &[Message],
        range: std::ops::Range<usize>,
        summary: String,
    ) -> io::Result<()> {
        self.validate_partial_compaction(messages, &range)?;
        self.add_summary(ContextSummary::new(range, summary, Some(messages.len()))?)
    }

    pub(super) fn add_summary(&mut self, summary: ContextSummary) -> io::Result<()> {
        if !matches!(self.tool_batch, JournalToolBatch::Inactive) {
            return Err(io::Error::other(
                "cannot compact while tool results are pending",
            ));
        }
        let compaction = ContextCompaction::replace(self.compaction(), summary.clone());
        self.checkpoint(Checkpoint::Compacted(summary))?;
        self.context.compaction = Some(compaction);
        self.context.advisor_pairing_rejected = false;
        self.context.prompt_cache.awaiting_rebuild = true;
        self.context.start_hook_outputs = Arc::default();
        self.context.usage = None;
        self.review_baseline = None;
        Ok(())
    }
}
