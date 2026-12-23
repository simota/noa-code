use std::io::{self, BufRead, BufReader, Seek};

use serde_json::Value;

use super::Storage;
use crate::{ContextCompaction, SessionJournal, compaction::ContextSummary};

impl SessionJournal {
    pub const TRANSCRIPT_LOCAL_GC_MIN_BYTES: u64 = 5 * 1024 * 1024;

    pub fn local_gc(&mut self, min_file_bytes: u64) -> io::Result<bool> {
        let Storage::File(journal_file, path) = &mut self.storage else {
            return Ok(false);
        };
        let Some(summary) = self
            .context
            .compaction
            .as_ref()
            .and_then(ContextCompaction::latest_full_summary)
            .cloned()
        else {
            return Ok(false);
        };
        let mut writer = journal_file.lock();
        let old_len = writer.file.metadata()?.len();
        if old_len <= min_file_bytes {
            return Ok(false);
        }
        writer.file.rewind()?;
        let mut raw_lines = Vec::new();
        {
            let mut reader = BufReader::new(&mut *writer.file);
            loop {
                let mut line = Vec::new();
                if reader.read_until(b'\n', &mut line)? == 0 {
                    break;
                }
                raw_lines.push(line);
            }
        }
        if raw_lines.len() < 2 {
            let _ = writer.file.seek(io::SeekFrom::End(0));
            return Ok(false);
        }
        let compact_index = raw_lines
            .iter()
            .enumerate()
            .skip(1)
            .rev()
            .find_map(|(i, line)| {
                let record: Value = serde_json::from_slice(line).ok()?;
                let compaction = record.get("context_compaction")?;
                compaction.get("start").is_none().then_some(i)
            });
        let Some(compact_index) = compact_index else {
            let _ = writer.file.seek(io::SeekFrom::End(0));
            return Ok(false);
        };
        let mut trimmed = Vec::with_capacity(old_len as usize / 2);
        trimmed.extend_from_slice(&raw_lines[0]);
        for line in &raw_lines[1..compact_index] {
            if let Ok(record) = serde_json::from_slice::<Value>(line)
                && let Some(obj) = record.as_object()
            {
                let drop_record = [
                    "message",
                    "tool_start",
                    "tool_result",
                    "tool_deferred",
                    "context_compaction",
                    "stop",
                    "completed",
                    "interrupted",
                    "rejected",
                    "conversation_rewind",
                ]
                .iter()
                .any(|key| obj.contains_key(*key));
                if !drop_record {
                    trimmed.extend_from_slice(line);
                }
            }
        }
        let placeholder = serde_json::to_vec(&serde_json::json!({
            "message": {
                "role": "user",
                "blocks": [{"type": "text", "text": ""}]
            }
        }))?;
        trimmed.extend_from_slice(&placeholder);
        trimmed.push(b'\n');
        let mut compacted_record: Value = serde_json::from_slice(&raw_lines[compact_index])?;
        compacted_record["context_compaction"]["after"] = serde_json::json!(1);
        let compacted_bytes = serde_json::to_vec(&compacted_record)?;
        trimmed.extend_from_slice(&compacted_bytes);
        trimmed.push(b'\n');
        for line in &raw_lines[(compact_index + 1)..] {
            trimmed.extend_from_slice(line);
        }
        let new_len = trimmed.len() as u64;
        if new_len >= old_len || (old_len - new_len) * 10 < old_len {
            let _ = writer.file.seek(io::SeekFrom::End(0));
            return Ok(false);
        }
        writer.file.set_len(0)?;
        writer.file.rewind()?;
        std::io::Write::write_all(&mut *writer.file, &trimmed)?;
        writer.file.sync_data()?;
        let _ = writer.file.seek(io::SeekFrom::End(0));
        let _ = path;
        let updated_summary = ContextSummary::new(0..1, summary.summary_text().to_owned(), None)?;
        self.context.compaction = Some(ContextCompaction::replace(None, updated_summary));
        Ok(true)
    }
}
