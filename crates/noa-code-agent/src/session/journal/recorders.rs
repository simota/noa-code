use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use noa_code_core::TokenUsage;
use serde_json::Value;

use super::{Checkpoint, JournalFile, JournalWriter, Record, request_usage_record};
use crate::{RecordedUsage, SessionJournal, session::RecalledPrompt};

#[derive(Clone, Default)]
pub struct UsageRecorder {
    pub(super) state: Arc<Mutex<ConcurrentUsage>>,
    scheduled_run: Option<Arc<OnceLock<String>>>,
}

#[derive(Default)]
pub(super) struct ConcurrentUsage {
    pub(super) file: Option<JournalFile>,
    pub(super) records: Vec<RecordedUsage>,
}

#[derive(Default)]
pub(super) struct PromptHistory {
    pub(super) file: Option<Weak<Mutex<JournalWriter>>>,
    pub(super) after: usize,
    pub(super) recalled: Vec<(usize, Vec<RecalledPrompt>)>,
    pub(super) turn_effort_update: Option<Option<String>>,
}

#[derive(Default)]
pub(super) struct WorkspaceHistory {
    pub(super) file: Option<Weak<Mutex<JournalWriter>>>,
    pub(super) added: BTreeSet<String>,
}

pub(super) fn added_workspace_record(directory: &str) -> Value {
    serde_json::json!({"added_working_directory":directory})
}

pub(super) fn recalled_prompts_record(after: usize, entries: &[RecalledPrompt]) -> Value {
    let entries: Vec<_> = entries.iter().map(RecalledPrompt::encode).collect();
    serde_json::json!({"recalled_prompts": [after, entries]})
}

impl UsageRecorder {
    pub(super) fn new(file: Option<JournalFile>) -> Self {
        Self {
            state: Arc::new(Mutex::new(ConcurrentUsage {
                file,
                records: Vec::new(),
            })),
            scheduled_run: None,
        }
    }

    pub fn scheduled_run(&self) -> Option<&str> {
        self.scheduled_run.as_ref()?.get().map(String::as_str)
    }

    pub fn with_scheduled_run_scope(mut self) -> Self {
        self.scheduled_run = Some(Arc::default());
        self
    }

    pub fn set_scheduled_run(&self, id: &str) {
        self.scheduled_run
            .as_ref()
            .expect("scheduled run scope")
            .set(id.to_owned())
            .expect("one scheduled run per turn");
    }

    pub fn record(&self, usage: RecordedUsage) -> io::Result<()> {
        let mut concurrent = self.state.lock().expect("concurrent session usage");
        if let Some(file) = &concurrent.file {
            file.write(&request_usage_record(&usage))?;
        }
        concurrent.records.push(usage);
        Ok(())
    }

    pub fn recorded_usage(&self) -> Vec<RecordedUsage> {
        self.state
            .lock()
            .expect("concurrent session usage")
            .records
            .clone()
    }
}

impl SessionJournal {
    pub fn usage_recorder(&self) -> UsageRecorder {
        self.usage.clone()
    }

    pub fn recorded_usage(&self) -> Cow<'_, [RecordedUsage]> {
        let concurrent = self.usage.state.lock().expect("concurrent session usage");
        if concurrent.records.is_empty() {
            return Cow::Borrowed(&self.context.recorded_usage);
        }
        Cow::Owned(
            self.context
                .recorded_usage
                .iter()
                .chain(&concurrent.records)
                .cloned()
                .collect(),
        )
    }

    pub fn record_context_usage(&mut self, usage: TokenUsage) -> io::Result<()> {
        self.checkpoint(Checkpoint::ContextUsage(usage.clone()))?;
        self.context.usage = Some(usage);
        Ok(())
    }

    pub fn record_request_usage(&mut self, usage: RecordedUsage) -> io::Result<()> {
        self.record(Record::RequestUsage(usage.clone()), || {
            request_usage_record(&usage)
        })?;
        self.context.recorded_usage.push(usage);
        Ok(())
    }
}
