use std::ffi::OsString;
use std::io;

use noa_code_core::StopReason;

use crate::conversation::Conversation;
use crate::prompt_loop::choose_session_thinking;
use crate::providers::{Backend, requires_explicit_model};
use crate::session_status::session_model_status;
use crate::{
    auto_permission, managed_sessions, model_controls, permission_controls, setup_wizards,
    statusline_setup, tui, workspace_move,
};

impl Conversation<'_, '_> {
    pub(crate) async fn change_directory(
        &mut self,
        argument: &str,
        options: &[OsString],
        rich: bool,
    ) -> io::Result<()> {
        let Some(target) =
            workspace_move::confirm(&self.config.cwd, self.permission_rules, argument, rich)?
        else {
            return Ok(());
        };
        if self.state.history.1 == Some(StopReason::ToolUse) {
            return Err(io::Error::other(
                "finish pending tool results before changing directory",
            ));
        }
        if !self.state.journal.is_saved() {
            let team_id = self.background.team_session_id();
            self.state.save_managed(
                &managed_sessions::Store::from_environment()?,
                self.config,
                team_id
                    .as_deref()
                    .or(self.first_session_id.as_deref())
                    .or(self.directories.session_id().as_deref()),
                false,
            )?;
            self.first_session_id.take();
            *self.save_next = false;
        }
        let transcript = self.state.journal.path().expect("saved session path");
        let directories = self.context_files.explicit_workspace_directories();
        let mut command = workspace_move::command(
            &target,
            Some((transcript, self.runtime.permissions.active_mode())),
            options,
            &directories,
            self.automatic_storage,
        )?;
        if requires_explicit_model(&self.config.model) {
            command.arg("--model").arg(&self.config.model);
        }
        self.state.carry_visited_transcripts(&mut command);
        self.background.cancel_and_wait().await;
        let extra_body =
            (self.provider == Backend::Anthropic).then(|| self.api.request_extra_body());
        self.state.journal.checkpoint_session_time()?;
        workspace_move::exec(command, &target, extra_body).await
    }

    pub(crate) async fn configure_settings(
        &mut self,
        argument: &str,
        composer: Option<&mut tui::Composer>,
    ) -> io::Result<()> {
        let rich = composer.is_some();
        self.config_controls
            .set_fullscreen(composer.as_deref().is_some_and(tui::Composer::fullscreen));
        let environment = if rich {
            model_controls::Environment::Rich
        } else {
            model_controls::Environment::Plain
        };
        let current_model = self.config.model.clone();
        let auto_compact = self.config_controls.auto_compaction_enabled();
        let before_thinking = self.model_controls.thinking();
        let thinking_lock = self
            .model_controls
            .thinking_lock(self.provider, Some(&current_model));
        let has_history = !self.state.history.0.is_empty();
        self.plugin_reload
            .show_config(
                self.config_controls,
                argument,
                (rich, has_history),
                (&current_model, thinking_lock),
                async |model| {
                    self.model_controls
                        .apply_configuration(
                            (self.provider, self.api),
                            self.runtime,
                            self.config,
                            &mut self.state.journal,
                            model,
                            environment,
                        )
                        .await
                        .unwrap_or_else(|error| tui::safe_text(&error.to_string()))
                },
            )
            .await?;
        self.runtime.checkpoints = self.config_controls.store();
        if auto_compact != self.config_controls.auto_compaction_enabled()
            || self.provider == Backend::Anthropic
                && before_thinking != self.model_controls.thinking()
        {
            self.model_controls.use_session_model(
                (self.provider, self.api),
                self.runtime,
                self.config,
            );
        }
        if current_model != self.config.model
            && let Some(composer) = composer
        {
            composer.set_model(session_model_status(
                self.model_controls,
                self.provider,
                self.config,
            ));
        }
        Ok(())
    }

    pub(crate) fn choose_thinking(&mut self) -> io::Result<()> {
        let before = self.model_controls.thinking();
        choose_session_thinking(self.model_controls, self.provider, Some(&self.config.model))?;
        if self.model_controls.thinking() != before {
            self.model_controls.use_session_model(
                (self.provider, self.api),
                self.runtime,
                self.config,
            );
        }
        Ok(())
    }

    pub(crate) fn permission_command(
        &mut self,
        command: permission_controls::Command<'_>,
        rich: bool,
    ) -> io::Result<Option<tui::Task>> {
        let description = command.run(
            &self.runtime.permissions,
            &self.config.cwd,
            (self.context_files, self.directories),
            rich,
            &self.model_controls.settings.wheel_preferences(),
        )?;
        self.runtime
            .permissions
            .record(self.config, &mut self.state.journal)?;
        Ok(description.map(|text| tui::Task::new(text.into_owned())))
    }

    pub(crate) async fn setup_auto_mode(&self, rich: bool) {
        self.runtime
            .permissions
            .setup_auto_mode(
                &self.config.cwd,
                &self.state.history.0,
                (self.provider, Some(&self.config.model), Some(self.api)),
                rich,
            )
            .await;
    }

    pub(crate) async fn setup_status_line(&self, argument: &str, rich: bool) {
        statusline_setup::run(argument, self.plugin_reload.config, rich, || {
            auto_permission::policy_client(
                self.model_controls.settings,
                self.provider,
                Some(&self.config.model),
                Some(self.api),
            )
        })
        .await;
    }

    pub(crate) async fn setup_cloud(&self, platform: setup_wizards::Platform, rich: bool) {
        setup_wizards::run(
            platform,
            self.model_controls.settings,
            self.plugin_reload.config,
            rich,
        )
        .await;
    }

    pub(crate) async fn select_model(
        &mut self,
        command: model_controls::Command<'_>,
        composer: Option<&mut tui::Composer>,
    ) -> io::Result<()> {
        let environment = if composer.is_some() {
            model_controls::Environment::Rich
        } else {
            model_controls::Environment::Plain
        };
        let report = self
            .model_controls
            .apply_command(
                (self.provider, self.api),
                self.runtime,
                self.config,
                &mut self.state.journal,
                command,
                environment,
            )
            .await?;
        if let Some(composer) = composer {
            composer.set_model(session_model_status(
                self.model_controls,
                self.provider,
                self.config,
            ));
        }
        println!("{report}");
        Ok(())
    }
}
