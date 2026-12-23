use std::io;
use std::path::Path;
use std::sync::{Arc, Weak};

use super::{
    Checkpoint, JournalFile, Record, Storage, added_workspace_record, recalled_prompts_record,
    title_record,
};
use crate::{
    SessionJournal,
    session::{
        GoalEvaluation, RecalledPrompt, ReviewBaseline, TaskInput, invalid, normalize_session_name,
        write,
    },
};

impl SessionJournal {
    pub fn name(&self) -> Option<String> {
        match &self.storage {
            Storage::File(file, _) => file.lock().name.clone(),
            _ => self.name.clone(),
        }
    }

    pub fn rename(&mut self, name: &str) -> io::Result<()> {
        if let Storage::File(file, _) = &self.storage {
            return file.rename(name);
        }
        let name = normalize_session_name(name)?;
        if self.name.as_deref() != Some(&name) {
            if let Storage::Memory(records) = &mut self.storage {
                records.push(Record::Rename(name.clone()));
            }
            self.name = Some(name);
        }
        Ok(())
    }

    pub fn name_recorder(&self) -> Option<impl Fn(&str) -> io::Result<()> + use<>> {
        let Storage::File(file, _) = &self.storage else {
            return None;
        };
        let file = file.clone();
        Some(move |name: &str| file.rename(name))
    }

    pub fn set_generated_title(&mut self, title: &str) -> io::Result<bool> {
        let title = normalize_session_name(title)?;
        if self.context.generated_title.as_deref() == Some(&title) {
            return Ok(false);
        }
        match &mut self.storage {
            Storage::File(file, _) => {
                let mut writer = file.lock();
                if writer.name.is_some() {
                    return Ok(false);
                }
                let result = write(writer.writable()?, &title_record(&title));
                writer.failed = result.is_err();
                result?;
            }
            Storage::Memory(records) if self.name.is_none() => {
                records.push(Record::Title(title.clone()));
            }
            Storage::Detached { .. } if self.name.is_none() => {}
            _ => return Ok(false),
        }
        self.context.generated_title = Some(title);
        Ok(true)
    }

    pub fn task_inputs(&self) -> &[Option<TaskInput>] {
        &self.task_inputs
    }

    pub fn recalled_prompts(&self) -> Vec<(usize, Vec<RecalledPrompt>)> {
        self.prompt_history
            .lock()
            .expect("prompt history")
            .recalled
            .clone()
    }

    pub fn recall_recorder(&self) -> impl Fn(&[String]) -> io::Result<()> + Send + Sync + use<> {
        let record = self.recall_draft_recorder();
        move |entries| {
            record(
                &entries
                    .iter()
                    .cloned()
                    .map(RecalledPrompt::from)
                    .collect::<Vec<_>>(),
            )
        }
    }

    pub fn workspace_directory_recorder(
        &self,
    ) -> impl Fn(&Path) -> io::Result<()> + Send + Sync + use<> {
        let history = Arc::clone(&self.workspace_history);
        move |path| {
            let directory = path
                .to_str()
                .filter(|_| path.is_absolute())
                .ok_or_else(|| invalid("added working directory must be an absolute UTF-8 path"))?;
            let mut history = history.lock().expect("workspace history");
            if history.added.contains(directory) {
                return Ok(());
            }
            if let Some(file) = history.file.as_ref().and_then(Weak::upgrade) {
                JournalFile(file).write(&added_workspace_record(directory))?;
            }
            history.added.insert(directory.to_owned());
            Ok(())
        }
    }

    pub fn recall_draft_recorder(
        &self,
    ) -> impl Fn(&[RecalledPrompt]) -> io::Result<()> + Send + Sync + use<> {
        let history = Arc::clone(&self.prompt_history);
        move |entries| {
            if entries.is_empty() {
                return Ok(());
            }
            let mut history = history.lock().expect("prompt history");
            let after = history.after;
            if let Some(file) = history.file.as_ref().and_then(Weak::upgrade) {
                JournalFile(file).write(&recalled_prompts_record(after, entries))?;
            }
            history.recalled.push((after, entries.to_vec()));
            Ok(())
        }
    }

    pub fn set_color(&mut self, color: Option<&str>) -> io::Result<()> {
        if self.context.color.as_deref() != color {
            self.record(Record::Color(color.map(str::to_owned)), || {
                crate::session::color_record(color)
            })?;
            self.context.color = color.map(str::to_owned);
        }
        Ok(())
    }

    pub fn record_git_branch(&mut self, branch: Option<&str>) -> io::Result<()> {
        if self.context.git_branch.as_deref() != branch {
            self.record(Record::GitBranch(branch.map(str::to_owned)), || {
                crate::session::git_branch_record(branch)
            })?;
            self.context.git_branch = branch.map(str::to_owned);
        }
        Ok(())
    }

    pub fn set_goal(&mut self, condition: Option<&str>) -> io::Result<()> {
        if condition.is_some_and(|text| text.trim().is_empty() || text.chars().count() > 4000) {
            return Err(invalid("invalid session goal"));
        }
        if self.context.goal.as_deref() != condition {
            self.record(
                Record::Goal(condition.map(str::to_owned)),
                || serde_json::json!({"session_goal":condition}),
            )?;
            self.context.goal = condition.map(str::to_owned);
        }
        Ok(())
    }

    pub fn record_goal_evaluation(
        &mut self,
        after: usize,
        evaluation: &GoalEvaluation,
    ) -> io::Result<()> {
        evaluation.validate(self.context.goal.as_deref())?;
        self.record(Record::GoalEvaluation(evaluation.clone()), || {
            evaluation.encode()
        })?;
        self.context
            .record_goal_evaluation(after, evaluation.clone());
        Ok(())
    }

    pub fn record_peer_idle_notice(&mut self, after: usize, notice: &str) -> io::Result<()> {
        self.checkpoint(Checkpoint::PeerIdleNotice(notice.to_owned()))?;
        self.context
            .peer_idle_notices
            .push((after, notice.to_owned()));
        Ok(())
    }

    pub fn review_baseline(&self) -> Option<&ReviewBaseline> {
        self.review_baseline.as_ref()
    }

    pub fn set_review_baseline(&mut self, baseline: Option<ReviewBaseline>) {
        self.review_baseline = baseline;
    }
}
