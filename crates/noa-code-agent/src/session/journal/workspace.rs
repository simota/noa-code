use std::io;
use std::path::Path;

use super::{JournalToolBatch, Record, directory_record, worktree_record};
use crate::{
    SessionJournal,
    session::{SessionWorktree, invalid},
};

impl SessionJournal {
    pub fn change_directory(&mut self, cwd: &Path, system: &str) -> io::Result<()> {
        self.check_directory_change(cwd, self.context.worktree.as_ref())?;
        self.record(
            Record::DirectoryChanged(cwd.to_owned(), system.to_owned()),
            || directory_record(cwd, system),
        )?;
        self.clear_workspace_history();
        Ok(())
    }

    pub fn recover_working_directory(&mut self, cwd: &Path, system: &str) -> io::Result<()> {
        let Some(worktree) = &self.context.worktree else {
            return self.change_directory(cwd, system);
        };
        match worktree.root.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
            Ok(_) => return Err(invalid("cannot detach an existing saved worktree")),
        };
        self.check_directory_change(cwd, None)?;
        self.record(
            Record::Worktree(None, Some((cwd.to_owned(), system.to_owned()))),
            || worktree_record(None, Some((cwd, system))),
        )?;
        self.context.worktree = None;
        self.clear_workspace_history();
        Ok(())
    }

    fn clear_workspace_history(&mut self) {
        self.review_baseline = None;
        self.context.file_checkpoints.clear();
        self.context.instruction_range = None;
    }

    fn check_directory_change(
        &self,
        cwd: &Path,
        worktree: Option<&SessionWorktree>,
    ) -> io::Result<()> {
        if !cwd.is_absolute() || cwd.to_str().is_none() {
            return Err(invalid("working directory must be an absolute UTF-8 path"));
        }
        if !matches!(self.tool_batch, JournalToolBatch::Inactive) {
            return Err(io::Error::other(
                "cannot change directory while tool results are pending",
            ));
        }
        if worktree.is_some_and(|worktree| !cwd.starts_with(&worktree.root)) {
            return Err(invalid("session directory is outside the saved worktree"));
        }
        Ok(())
    }

    pub fn bind_worktree(
        &mut self,
        worktree: SessionWorktree,
        directory: Option<(&Path, &str)>,
    ) -> io::Result<()> {
        if self.context.worktree.as_ref() == Some(&worktree) && directory.is_none() {
            return Ok(());
        }
        worktree.validate()?;
        if let Some((cwd, _)) = directory {
            self.check_directory_change(cwd, Some(&worktree))?;
        }
        self.record(
            Record::Worktree(
                Some(worktree.clone()),
                directory.map(|(cwd, system)| (cwd.to_owned(), system.to_owned())),
            ),
            || worktree_record(Some(&worktree), directory),
        )?;
        self.context.worktree = Some(worktree);
        if directory.is_some() {
            self.clear_workspace_history();
        }
        Ok(())
    }
}
