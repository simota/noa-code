use std::path::Path;
use std::sync::Arc;

use super::{PromptSelection, Selection, Session};
use crate::tui;

impl Session {
    pub(super) fn selection(&self) -> Option<Arc<Selection>> {
        self.active
            .read()
            .expect("IDE connection")
            .as_ref()
            .and_then(|connection| connection.state.selection())
    }

    pub(crate) fn connected_to_editor(&self) -> bool {
        self.active
            .read()
            .expect("IDE connection")
            .as_ref()
            .is_some_and(|editor| editor.state.live())
    }

    pub(crate) fn take_mentions<'a>(&'a self, cwd: &'a Path) -> impl Iterator<Item = String> + 'a {
        let mentions = self
            .active
            .read()
            .expect("IDE connection")
            .as_ref()
            .map(|editor| editor.state.take_mentions())
            .unwrap_or_default();
        mentions
            .into_iter()
            .filter_map(move |mention| mention.reference(cwd, &self.rules))
    }

    pub(crate) fn permitted_selection(
        &self,
        selection: &PromptSelection,
        cwd: &Path,
    ) -> Option<Arc<Selection>> {
        let selection = match selection {
            PromptSelection::Current => self.selection(),
            PromptSelection::Submitted(selection) => selection.clone(),
        }?;
        self.rules
            .open_workspace_file(cwd, &selection.path, &[])
            .ok()?;
        Some(selection)
    }

    pub(crate) fn prompt_context(&self, selection: &PromptSelection, cwd: &Path) -> Option<String> {
        self.permitted_selection(selection, cwd)
            .map(|selection| selection.context(cwd))
    }

    pub(crate) fn attach(&self, task: &mut tui::Task, cwd: &Path) {
        task.add_submit_context(
            self.prompt_context(&task.ide_selection(), cwd)
                .into_iter()
                .collect(),
        );
    }
}
