use super::Composer;
use crate::permission_controls;
use crate::tui::editor::QueuedDraft;
use crate::tui::input_mode::{InputMode, prompt_size};
use crate::tui::text::safe_text;
use crate::tui::{diff_panel, transcript};
use std::io;
use std::sync::Arc;

impl Composer {
    fn diff_panel_available(&self, (width, height): (u16, u16)) -> bool {
        self.renderer.fullscreen()
            && !self.focused()
            && self.teammate.is_none()
            && diff_panel::region(width, height.saturating_sub(4)).is_some()
    }

    pub(in crate::tui) fn maybe_open_diff(&self) {
        let Some(workspace) = &self.diff_workspace else {
            return;
        };
        if !workspace.has_edits() {
            return;
        }
        let size = prompt_size();
        if !self.diff_panel_available(size) {
            return;
        }
        let rules = self
            .permission_controls
            .as_ref()
            .map(permission_controls::Controls::rules);
        if rules.is_some_and(noa_code_tools::PermissionRules::has_read_restrictions) {
            return;
        }
        let mut panel = self.diff_panel.lock().expect("diff panel");
        if panel.should_auto_open(size.0) {
            panel.open(workspace.clone(), rules);
        }
    }

    pub(in crate::tui) fn toggle_diff_panel(&self) -> Result<bool, String> {
        let mut panel = self.diff_panel.lock().expect("diff panel");
        if panel.close_file() && panel.is_open() {
            return Ok(true);
        }
        if panel.is_open() {
            panel.close();
            panel.remember(false)?;
            return Ok(true);
        }
        let rules = self
            .permission_controls
            .as_ref()
            .map(permission_controls::Controls::rules);
        if rules.is_some_and(noa_code_tools::PermissionRules::has_read_restrictions) {
            return Err(diff_panel::RESTRICTED.into());
        }
        if !self.diff_panel_available(prompt_size()) {
            return Ok(false);
        }
        let workspace = self.diff_workspace.clone().unwrap_or_else(|| {
            Arc::new(crate::review::comparison::Workspace::new(
                self.cwd.clone(),
                rules,
            ))
        });
        panel.open(workspace, rules);
        panel.remember(true)?;
        Ok(true)
    }

    pub(crate) fn set_diff_workspace(
        &mut self,
        workspace: Option<Arc<crate::review::comparison::Workspace>>,
    ) {
        self.diff_workspace = workspace;
    }

    pub(in crate::tui) fn diff_report(&self) -> String {
        let rules = self
            .permission_controls
            .as_ref()
            .map(permission_controls::Controls::rules);
        diff_panel::report(&self.cwd, self.diff_workspace.as_deref(), rules)
    }

    pub(in crate::tui) fn take_prompt_diff(&self, text: &str) -> Option<crate::review::PromptDiff> {
        if self.viewing_teammate() || !diff_panel::accepts_attachment(text, self.slash_commands) {
            return None;
        }
        self.diff_panel.lock().expect("diff panel").asked.take()
    }

    pub(in crate::tui) fn restore_prompt_diff(&self, drafts: &mut [QueuedDraft]) {
        let mut panel = self.diff_panel.lock().expect("diff panel");
        for draft in drafts.iter_mut().rev() {
            panel.asked = panel.asked.take().or_else(|| draft.diff.take());
            draft.diff = None;
        }
    }

    pub(super) fn open_diff_dialog(&self) -> io::Result<()> {
        let report = self.diff_report();
        if report == diff_panel::NO_UNCOMMITTED_CHANGES
            && self.diff_workspace.as_ref().is_none_or(|workspace| {
                let rules = self
                    .permission_controls
                    .as_ref()
                    .map(permission_controls::Controls::rules);
                workspace.turn_numbers(rules).is_empty()
            })
        {
            return super::super::print_report(None, &report);
        }
        let _mode = InputMode::enter()?;
        let Some(mut dialog) = self.diff_dialog(&report)? else {
            return transcript::Transcript::open_report("Workspace changes", &report);
        };
        loop {
            match dialog.read()? {
                diff_panel::DialogAction::Keep => {}
                diff_panel::DialogAction::Close => return Ok(()),
                diff_panel::DialogAction::Attach(diff) => {
                    drop(dialog);
                    println!(
                        "Next prompt includes the diff for {}",
                        safe_text(&diff.path)
                    );
                    self.diff_panel.lock().expect("diff panel").asked = Some(diff);
                    return Ok(());
                }
            }
        }
    }

    pub(in crate::tui) fn diff_dialog(
        &self,
        report: &str,
    ) -> io::Result<Option<diff_panel::Dialog>> {
        let rules = self
            .permission_controls
            .as_ref()
            .map(permission_controls::Controls::rules);
        diff_panel::Dialog::open(report, self.diff_workspace.clone(), rules)
    }
}
