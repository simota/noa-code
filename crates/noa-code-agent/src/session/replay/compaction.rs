use std::io::{self};
use std::sync::Arc;

use noa_code_core::StopReason;
use serde_json::Value;

use super::ReplayState;
use crate::{
    COMPACTED_REPORT, ContextCompaction, PARTIALLY_COMPACTED_REPORT,
    compaction::ContextSummary,
    session::{invalid, take_field, validate_partial_compaction},
};

impl ReplayState {
    pub(super) fn compact(&mut self, record: &mut Value) -> io::Result<()> {
        if record.as_object().is_none_or(|fields| fields.len() != 1)
            || self.stop == Some(StopReason::ToolUse)
        {
            return Err(invalid("invalid conversation compaction record"));
        }
        let value = &mut record["context_compaction"];
        let automatic = value["trigger"] == "auto";
        let index = |value: &Value| value.as_u64().and_then(|count| usize::try_from(count).ok());
        let after = index(&value["after"])
            .ok_or_else(|| invalid("invalid conversation compaction boundary"))?;
        let previous = self.context.compaction.as_ref();
        let (range, report, partial) = if let Some(start) = value.get("start") {
            let start = index(start).ok_or_else(|| invalid("invalid partial compaction start"))?;
            if automatic && after >= self.messages.len() {
                return Err(invalid(
                    "automatic compaction must retain the current prompt",
                ));
            }
            let range = start..after;
            if automatic && start != 0 {
                if !crate::compaction::can_compact_tool_history(&self.messages, previous, &range)
                    || !crate::compaction::has_tool_call(&self.messages[after])
                {
                    return Err(invalid("invalid automatic tool history compaction"));
                }
            } else {
                validate_partial_compaction(&self.messages, previous, &range)?;
            }
            (range, PARTIALLY_COMPACTED_REPORT, Some(self.messages.len()))
        } else {
            if automatic {
                return Err(invalid(
                    "automatic compaction must retain the current prompt",
                ));
            }
            let range = 0..after;
            if after != self.messages.len() || previous.is_some_and(|c| !c.has_new_messages(&range))
            {
                return Err(invalid("invalid conversation compaction boundary"));
            }
            (range, COMPACTED_REPORT, None)
        };
        let mut summary = ContextSummary::new(range, take_field(value, "summary")?, partial)?;
        if automatic {
            summary = summary.mark_automatic();
        }
        self.context.compaction = Some(ContextCompaction::replace(previous, summary));
        self.context.advisor_pairing_rejected = false;
        self.context.prompt_cache.awaiting_rebuild = true;
        self.context.start_hook_outputs = Arc::default();
        self.context.usage = None;
        self.review_baseline = None;
        if automatic {
            self.stop = Some(StopReason::Continue);
            self.completed_report = None;
        } else {
            self.stop = Some(StopReason::EndTurn);
            self.completed_report = Some(report.into());
        }
        Ok(())
    }
}
