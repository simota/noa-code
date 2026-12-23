use std::io;

use crate::conversation::Conversation;
use crate::{tui, workflows};

impl Conversation<'_, '_> {
    fn show_workflows(
        &mut self,
        command: workflows::runtime::Command<'_>,
        rich: bool,
    ) -> io::Result<()> {
        let disabled = self.model_controls.settings.workflows_disabled();
        let plugins = self
            .plugin_reload
            .discover(self.model_controls.settings)
            .active;
        if rich
            && !disabled
            && matches!(command, workflows::runtime::Command::List)
            && !self.runtime.workflows.list().is_empty()
        {
            let _ = workflows::runtime::run_interactive_view(
                &self.runtime.workflows,
                &self.config.cwd,
                self.plugin_reload.config,
            )?;
            return Ok(());
        }
        let report = self.runtime.workflows.render_command(
            command,
            &self.config.cwd,
            (
                self.plugin_reload.config,
                &plugins,
                self.model_controls.settings.trusts_project_workflows(),
            ),
            disabled,
        );
        if !report.is_empty() {
            println!("{}", tui::safe_text(&report));
        }
        Ok(())
    }

    pub(crate) fn workflow_launch_prompt(&self, text: &str) -> Option<String> {
        let settings = self.model_controls.settings;
        if settings.workflows_disabled() {
            return None;
        }
        let plugins = self.plugin_reload.discover(settings).active;
        workflows::command_launch_prompt(
            text,
            |name| self.context_files.user_skill(name),
            |name| {
                workflows::catalog::find_workflow(
                    name,
                    &self.config.cwd,
                    self.plugin_reload.config,
                    &plugins,
                    settings.trusts_project_workflows(),
                )
                .is_some()
            },
        )
    }

    pub(crate) fn handle_workflow_command(&mut self, text: &str, rich: bool) -> io::Result<bool> {
        if let Some(command) = workflows::runtime::Command::parse(text) {
            if matches!(command, workflows::runtime::Command::Run { .. })
                && self.workflow_launch_prompt(text).is_some()
            {
                return Ok(false);
            }
            self.show_workflows(command, rich)?;
            return Ok(true);
        }
        if tui::split_command(text).0 == "/workflow-authoring" {
            if self.model_controls.settings.workflows_disabled() {
                println!("Dynamic workflows are disabled.");
            } else {
                println!("{}", workflows::catalog::WORKFLOW_AUTHORING_SKILL_BODY);
            }
            return Ok(true);
        }
        Ok(false)
    }
}
