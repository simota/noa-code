use std::io;
use std::sync::Weak;

use super::{Checkpoint, JournalFile, Record, Storage, permission_record};
use crate::{
    SessionJournal,
    session::{TaskInput, model_selection_record, working_model_selection_record},
};

impl SessionJournal {
    pub fn select_model(&mut self, model: &str, effort: &str) -> io::Result<()> {
        self.model_recorder()(model, effort)
    }

    pub fn model_recorder(&self) -> impl Fn(&str, &str) -> io::Result<()> + use<> {
        let file = match &self.storage {
            Storage::File(file, _) => Some(file.clone()),
            Storage::Memory(_) | Storage::Detached { .. } => None,
        };
        let history = self.prompt_history.clone();
        move |model, effort| {
            let current = file.clone().or_else(|| {
                history
                    .lock()
                    .expect("prompt history")
                    .file
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .map(JournalFile)
            });
            if let Some(file) = current {
                file.write(&model_selection_record(model, effort))?;
            }
            Ok(())
        }
    }

    pub fn working_model_recorder(
        &self,
    ) -> impl Fn(&str, &str, Option<&str>) -> io::Result<()> + use<> {
        let history = self.prompt_history.clone();
        move |model, effort, turn_effort| {
            let mut history = history.lock().expect("prompt history");
            if let Some(file) = history.file.as_ref().and_then(Weak::upgrade) {
                JournalFile(file).write(&working_model_selection_record(
                    model,
                    effort,
                    turn_effort,
                ))?;
            }
            history.turn_effort_update = Some(turn_effort.map(str::to_owned));
            Ok(())
        }
    }

    pub fn turn_effort(&self) -> Option<String> {
        self.prompt_history
            .lock()
            .expect("prompt history")
            .turn_effort_update
            .clone()
            .unwrap_or_else(|| self.context.turn_effort.clone())
    }

    pub fn select_permission_mode(&mut self, mode: &str) -> io::Result<()> {
        self.pending_permission = None;
        self.record(Record::PermissionSelection(mode.to_owned()), || {
            permission_record(mode)
        })?;
        self.permission_mode = Some(mode.to_owned());
        self.context.select_plan_mode(mode);
        Ok(())
    }

    pub fn defer_permission_mode(&mut self, mode: &str) {
        self.pending_permission = Some(mode.to_owned());
        self.permission_mode = Some(mode.to_owned());
        self.context.select_plan_mode(mode);
    }

    pub fn permission_mode(&self) -> Option<&str> {
        self.permission_mode.as_deref()
    }

    pub fn set_next_task(&mut self, task: Option<TaskInput>) {
        self.set_next_task_with_model(task, None);
    }

    pub fn set_next_task_with_model(&mut self, task: Option<TaskInput>, model: Option<String>) {
        self.next_task = task;
        self.next_turn_model = model;
    }

    pub fn turn_model(&self) -> Option<&str> {
        self.context.turn_model.as_deref()
    }

    pub fn reset_turn_selection(&mut self) -> io::Result<()> {
        if self.turn_model().is_some() || self.turn_effort().is_some() {
            self.checkpoint(Checkpoint::TurnSelectionReset)?;
            self.context.turn_model = None;
            self.context.turn_effort = None;
            self.prompt_history
                .lock()
                .expect("prompt history")
                .turn_effort_update = None;
        }
        Ok(())
    }
}
