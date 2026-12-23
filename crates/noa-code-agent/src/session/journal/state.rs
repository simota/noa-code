use std::io;
use std::sync::{Arc, Mutex};

use noa_code_core::FileLineChanges;
use serde_json::{Map, Value};

use super::{Checkpoint, Record};
use crate::{
    ContextCompaction, SessionJournal,
    session::{ScheduledRun, SessionContext},
};

impl SessionJournal {
    pub fn compaction(&self) -> Option<&ContextCompaction> {
        self.context.compaction.as_ref()
    }

    pub fn context(&self) -> &SessionContext {
        &self.context
    }

    pub fn live_line_changes(&self) -> Arc<Mutex<FileLineChanges>> {
        self.live_line_changes.clone()
    }

    pub fn record_file_reads(&mut self, reads: Vec<Value>) -> io::Result<()> {
        if self.context.file_reads.is_none() && reads.is_empty() {
            return Ok(());
        }
        let reads = Value::Array(reads);
        if self.context.file_reads.as_deref() == Some(&reads) {
            return Ok(());
        }
        let reads = Arc::new(reads);
        self.checkpoint(Checkpoint::FileReads(reads.clone()))?;
        self.context.file_reads = Some(reads);
        Ok(())
    }

    pub fn record_mcp_skill_manifests(&mut self, manifests: Vec<Value>) -> io::Result<()> {
        if self.context.mcp_skill_manifests != manifests {
            self.checkpoint(Checkpoint::McpSkillManifests(manifests.clone()))?;
            self.context.mcp_skill_manifests = manifests;
        }
        Ok(())
    }

    pub fn record_scheduled_tasks(&mut self, tasks: Vec<serde_json::Value>) -> io::Result<()> {
        if self.context.scheduled_tasks != tasks {
            self.record(
                Record::Checkpoint(Checkpoint::ScheduledTasks(tasks.clone())),
                || serde_json::json!({"scheduled_tasks": tasks}),
            )?;
            self.context.scheduled_tasks = tasks;
        }
        Ok(())
    }

    pub fn start_scheduled_run(&mut self, run: ScheduledRun) -> io::Result<()> {
        self.record(
            Record::Checkpoint(Checkpoint::ScheduledRun(Some(run.clone()))),
            || serde_json::json!({"scheduled_run":run.encode()}),
        )?;
        self.context.active_scheduled_run = Some(run.id.clone());
        self.context.scheduled_runs.push(run);
        Ok(())
    }

    pub fn clear_scheduled_run(&mut self) -> io::Result<()> {
        if self.context.active_scheduled_run.is_some() {
            self.record(
                Record::Checkpoint(Checkpoint::ScheduledRun(None)),
                || serde_json::json!({"scheduled_run":null}),
            )?;
            self.context.active_scheduled_run = None;
        }
        Ok(())
    }

    pub fn record_task_list(&mut self, list: Map<String, Value>) -> io::Result<()> {
        if self.context.task_list != list {
            self.record(
                Record::Checkpoint(Checkpoint::TaskList(list.clone())),
                || serde_json::json!({"task_list":list}),
            )?;
            self.context.task_list = list;
        }
        Ok(())
    }

    pub fn set_task_list_expanded(&mut self, expanded: bool) -> io::Result<()> {
        if self.context.task_list_expanded != expanded {
            self.record(
                Record::TaskListExpanded(expanded),
                || serde_json::json!({"task_list_expanded":expanded}),
            )?;
            self.context.task_list_expanded = expanded;
        }
        Ok(())
    }
}
