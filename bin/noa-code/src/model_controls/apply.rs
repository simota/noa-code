use super::*;

pub(crate) async fn drive_turn_during_model_switch<W: Future, S: Future>(
    work: Pin<&mut W>,
    completed: &mut Option<W::Output>,
    switch: S,
) -> S::Output {
    if completed.is_some() {
        return switch.await;
    }
    let mut switch = std::pin::pin!(switch);
    tokio::select! {
        report = &mut switch => report,
        result = work => {
            *completed = Some(result);
            switch.await
        }
    }
}

pub(crate) struct SelectionSnapshot {
    model: String,
    effort: String,
    thinking: ThinkingConfig,
    fast: FastPreference,
}

impl<'a> Controls<'a> {
    pub(crate) fn selection_snapshot(&self, config: &SessionConfig) -> SelectionSnapshot {
        SelectionSnapshot {
            model: config.model.clone(),
            effort: config.effort.clone(),
            thinking: self.thinking(),
            fast: self.fast_preference(),
        }
    }

    pub(crate) fn selection_changed(
        &self,
        backend: Backend,
        before: &SelectionSnapshot,
        config: &SessionConfig,
    ) -> bool {
        config.model != before.model
            || config.effort != before.effort
            || self.fast_preference() != before.fast
            || backend == Backend::Anthropic && self.thinking() != before.thinking
    }

    pub(crate) fn prepare_change<'call>(
        &'call self,
        command: Command<'call>,
        current: &'call SelectedModel,
        choice: &'call Choice,
        api: Option<&'call Api>,
        environment: Environment,
    ) -> futures_util::future::LocalBoxFuture<'call, Result<PreparedSwitch, String>> {
        Box::pin(async move {
            if let (Command::Model(name), Some(model)) = (command, &choice.model)
                && !name.is_empty()
            {
                self.confirm_selection(current.backend, name, model, api)
                    .await
                    .map_err(|(_, message)| message)?;
            }
            if let (Some(hooks), Some(model)) = (&self.switch_hooks, &choice.model) {
                let source = match command {
                    Command::Model("") | Command::ModelChoice(_) => SwitchSource::Picker,
                    _ => SwitchSource::Command,
                };
                let interactive = !matches!(environment, Environment::Print)
                    && matches!(command, Command::Model(_) | Command::ModelChoice(_));
                let mut prepared = hooks
                    .before(
                        self.settings,
                        (current.backend, &current.model, model),
                        (source, choice.requested_model.as_deref(), interactive),
                    )
                    .await?;
                prepared.wait_for_sdk_post = matches!(environment, Environment::Print)
                    && matches!(command, Command::Model(name) if !name.is_empty());
                return Ok(prepared);
            }
            Ok(PreparedSwitch::default())
        })
    }

    pub(crate) async fn complete_change(
        &self,
        mut prepared: PreparedSwitch,
        report: String,
    ) -> String {
        if let Some(hooks) = &self.switch_hooks
            && let Some(dispatched) = hooks.after(&mut prepared)
        {
            let _ = dispatched.await;
        }
        prepared.report(report)
    }

    pub fn accept(&self, choice: Choice, selection: &mut SelectedModel) -> String {
        let mut message = choice.message;
        let was_fast = self.fast_mode_for(selection.backend, &selection.model);
        if let Some(model) = choice.model {
            selection.model = model;
            if let Some(hooks) = &self.switch_hooks {
                hooks.select(selection.backend, &selection.model);
            }
            if let Some(warning) =
                self.report_active_context_window(selection.backend, &selection.model, true)
            {
                message.push('\n');
                message.push_str(&warning);
            }
        }
        selection.effort = choice.effective_effort;
        if let Some(effort) = choice.effort {
            self.session_effort.replace(Some(effort));
        }
        if let Some((mode, save)) = choice.fast_mode {
            {
                let mut options = self.fast_options.write().expect("fast mode options");
                options.preference = mode;
                if !save {
                    options.print_opt_in = Some(mode != FastPreference::Off);
                }
            }
            if save {
                let saved = self
                    .personal
                    .ok_or_else(|| io::Error::other("no personal settings directory"))
                    .and_then(|user| {
                        Settings::save_fast_mode(
                            user,
                            mode != FastPreference::Off,
                            mode == FastPreference::Fable,
                        )
                    });
                if let Err(error) = saved {
                    message.push_str(&format!(
                        "\nCannot save the choice for new sessions: {error}"
                    ));
                }
            }
        } else {
            let is_fast = self.fast_mode_for(selection.backend, &selection.model);
            if was_fast != is_fast {
                message.push_str(if is_fast {
                    "\nFast mode ON"
                } else {
                    "\nFast mode OFF"
                });
                if !is_fast && self.settings.fast_mode_per_session() {
                    self.fast_options
                        .write()
                        .expect("fast mode options")
                        .preference = FastPreference::Off;
                }
            }
        }
        if choice.saved_model.is_some() || choice.save_effort {
            let model = self.settings.request_model(
                selection.backend,
                &selection.model,
                self.settings.permissions.planning(),
            );
            let session_effort = self.session_effort.borrow();
            let effort = choice.save_effort.then(|| {
                (
                    model.as_ref(),
                    session_effort.as_deref().expect("selected effort"),
                )
            });
            let saved = self
                .personal
                .ok_or_else(|| io::Error::other("no personal settings directory"))
                .and_then(|user| {
                    Settings::save_model_choice(
                        &self.settings.directories,
                        user,
                        choice.saved_model.as_deref(),
                        effort,
                    )
                });
            if let Err(error) = saved {
                message.push_str(&format!(
                    "\nCannot save the choice for new sessions: {error}"
                ));
            }
        }
        message
    }

    pub async fn apply_configuration(
        &mut self,
        (backend, api): (Backend, &Api),
        runtime: &mut Runtime,
        config: &mut SessionConfig,
        journal: &mut SessionJournal,
        model: Option<&str>,
        environment: Environment,
    ) -> io::Result<String> {
        self.apply_command(
            (backend, api),
            runtime,
            config,
            journal,
            Command::configure_model(model),
            environment,
        )
        .await
    }

    pub fn apply_command<'call>(
        &'call mut self,
        (backend, api): (Backend, &'call Api),
        runtime: &'call mut Runtime,
        config: &'call mut SessionConfig,
        journal: &'call mut SessionJournal,
        command: Command<'call>,
        environment: Environment,
    ) -> futures_util::future::LocalBoxFuture<'call, io::Result<String>> {
        Box::pin(async move {
            let selection = SelectedModel {
                backend,
                model: config.model.clone(),
                effort: config.effort.clone(),
            };
            let action = self.command(command, environment, &selection)?;
            let mut selection = selection;
            let choice = match action {
                Action::Notice(report) => return Ok(report),
                Action::Change(choice) => choice,
                Action::AutoCompact(window) => {
                    let report = self.set_auto_compact_window(&selection, window);
                    (runtime.agent.client, runtime.agent.fallback) =
                        self.clients(backend, api, config);
                    return Ok(report);
                }
            };
            let prepared = match self
                .prepare_change(command, &selection, &choice, Some(api), environment)
                .await
            {
                Ok(prepared) => prepared,
                Err(report) => return Ok(report),
            };
            let report = match self.accept_recorded(choice, &mut selection, |model, effort| {
                journal.select_model(model, effort)
            }) {
                Ok(report) => report,
                Err(error) => return Ok(format!("Cannot record model selection: {error}")),
            };
            config.model = selection.model;
            config.effort = selection.effort;
            self.use_session_model((backend, api), runtime, config);
            Ok(self.complete_change(prepared, report).await)
        })
    }

    pub(super) fn accept_recorded(
        &self,
        choice: Choice,
        selection: &mut SelectedModel,
        record: impl FnOnce(&str, &str) -> io::Result<()>,
    ) -> io::Result<String> {
        let model = choice.model.as_deref().unwrap_or(&selection.model);
        if model != selection.model || choice.effective_effort != selection.effort {
            record(model, &choice.effective_effort)?;
        }
        Ok(self.accept(choice, selection))
    }

    pub fn use_session_model(
        &self,
        (backend, api): (Backend, &Api),
        runtime: &mut Runtime,
        config: &SessionConfig,
    ) {
        self.update_subagent_model(config);
        if let Some(hooks) = &self.switch_hooks {
            hooks.select(backend, &config.model);
        }
        (runtime.agent.client, runtime.agent.fallback) = self.clients(backend, api, config);
    }

    pub fn update_subagent_model(&self, config: &SessionConfig) {
        self.set_subagent_model(&config.model, &config.effort);
    }

    pub(super) fn set_subagent_model(&self, model: &str, effort: &str) {
        if let Some(parent) = &self.subagent_model {
            *parent.write().expect("session model selection") =
                (model.to_owned(), effort.to_owned());
        }
    }
}
