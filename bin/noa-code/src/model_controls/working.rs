use super::*;

type RecordWorkingModel = dyn Fn(&str, &str, Option<&str>) -> io::Result<()>;

#[derive(Clone)]
pub(crate) struct Working<'a, 'settings> {
    pub(super) controls: &'a Controls<'settings>,
    pub(super) provider: Backend,
    pub(super) api: &'a Api,
    pub(super) config: Rc<RefCell<SessionConfig>>,
    pub(super) turn_fast: FastPreference,
    pub(super) version: Rc<Cell<u64>>,
    pub(super) active: RequestModelsSlot,
    pub(super) pending_effort: PendingEffortSlot,
    pub(super) turn_model: Arc<RwLock<Option<String>>>,
    cache: ModelCache,
    pub(super) record: Rc<RecordWorkingModel>,
}

impl<'a, 'settings> Working<'a, 'settings> {
    pub(crate) fn new(
        controls: &'a Controls<'settings>,
        (provider, api): (Backend, &'a Api),
        config: &SessionConfig,
        journal: &SessionJournal,
        (active, pending_effort): (RequestModelsSlot, PendingEffortSlot),
        cache: ModelCache,
    ) -> Self {
        let turn_fast = controls
            .fast_options
            .read()
            .expect("fast mode options")
            .turn_preference;
        Self {
            controls,
            provider,
            api,
            config: Rc::new(RefCell::new(config.clone())),
            turn_fast: turn_fast
                .unwrap_or_else(|| controls.fast_preference_for_turn(provider, &config.model)),
            version: Rc::default(),
            active,
            pending_effort,
            turn_model: Arc::default(),
            cache,
            record: Rc::new(journal.working_model_recorder()),
        }
    }

    pub(crate) fn label(&self) -> (String, Option<FastModeCooldown>) {
        crate::session_model_status(self.controls, self.provider, &self.config.borrow())
    }

    pub(crate) fn connection_status(&self) -> Option<crate::providers::CloudStatus> {
        let settings = self.controls.settings;
        let config = self.config.borrow();
        let model = settings.request_model(
            self.provider,
            &config.model,
            settings.permissions.planning(),
        );
        self.api.connection_status(&model)
    }

    pub(crate) fn usage_api(&self) -> Option<Api> {
        (self.provider == Backend::Anthropic).then(|| self.api.clone())
    }

    pub(crate) fn context_report(
        &self,
        snapshot: &crate::context_view::Snapshot,
        all: bool,
    ) -> crate::context_view::TerminalReport {
        snapshot.terminal_report(
            &self
                .controls
                .context_window(self.provider, &self.request_config().model),
            self.provider == Backend::Anthropic,
            all,
        )
    }

    pub(crate) fn update_status_line(&self, status: &crate::tui::WorkingStatus) {
        let config = self.config.borrow();
        status.model(
            self.controls.context_window(self.provider, &config.model),
            &config.effort,
            self.controls.fast_mode_for(self.provider, &config.model),
            self.controls.thinking().enabled(),
        );
    }

    pub(crate) fn use_sdk_selection(&mut self, model: &str, effort: &str) {
        let pending = self.pending_turn_effort();
        {
            let mut config = self.config.borrow_mut();
            if model != config.model {
                self.version.set(self.version.get() + 1);
            }
            model.clone_into(&mut config.model);
            effort.clone_into(&mut config.effort);
        }
        let (level, from_skill) = pending.unwrap_or_else(|| (effort.to_owned(), false));
        self.apply_turn_effort(&level, from_skill);
    }

    pub(crate) fn record_sdk_selection(&mut self, model: &str, effort: &str) -> io::Result<()> {
        let pending = self.pending_turn_effort();
        let turn_effort = pending.as_ref().and_then(|(level, from_skill)| {
            (*from_skill || level != effort).then_some(level.as_str())
        });
        (self.record)(model, effort, turn_effort)
    }

    pub(crate) fn fast_cooldown(&self) -> Option<FastModeCooldown> {
        (self.turn_fast != FastPreference::Off).then(|| self.controls.fast_cooldown.clone())
    }

    pub(crate) async fn command(&mut self, command: Command<'_>) -> io::Result<String> {
        self.apply_command(command, Environment::Rich).await
    }

    pub(crate) async fn attached_command(&mut self, command: Command<'_>) -> io::Result<String> {
        self.apply_command(command, Environment::Plain).await
    }

    pub(crate) async fn attached_picker(
        &mut self,
        request: ModelPickerRequest,
    ) -> Result<ModelPickerReply, String> {
        let (model, effort) = self.selection();
        match request {
            ModelPickerRequest::Show => Ok(ModelPickerReply::Menu(self.controls.model_picker(
                &SelectedModel {
                    backend: self.provider,
                    model,
                    effort,
                },
            ))),
            ModelPickerRequest::Select(choice) => self
                .attached_command(Command::ModelChoice(&choice))
                .await
                .map(|message| ModelPickerReply::Applied { message })
                .map_err(|error| error.to_string()),
        }
    }

    pub(crate) fn switch_after_refusal(&mut self, model: &str) -> io::Result<()> {
        let (_, effort) = self.selection();
        self.record_sdk_selection(model, &effort)?;
        self.use_sdk_selection(model, &effort);
        Ok(())
    }

    pub(crate) fn selection(&self) -> (String, String) {
        let config = self.config.borrow();
        (config.model.clone(), config.effort.clone())
    }

    pub(super) async fn apply_command(
        &mut self,
        command: Command<'_>,
        environment: Environment,
    ) -> io::Result<String> {
        let (model, effort) = self.selection();
        let mut selection = SelectedModel {
            backend: self.provider,
            model,
            effort,
        };
        let choice = match self.controls.command(command, environment, &selection)? {
            Action::Notice(report) => return Ok(report),
            Action::Change(choice) => choice,
            Action::AutoCompact(_) => unreachable!("auto-compaction waits for the end of the turn"),
        };
        let prepared = match self
            .controls
            .prepare_change(command, &selection, &choice, Some(self.api), environment)
            .await
        {
            Ok(prepared) => prepared,
            Err(report) => return Ok(report),
        };
        if !prepared.permits_warm_switch
            && matches!(environment, Environment::Rich)
            && self.provider == Backend::Anthropic
            && let Some(model) = choice
                .model
                .as_deref()
                .filter(|model| *model != selection.model)
        {
            let settings = self.controls.settings;
            let model =
                settings.request_model(self.provider, model, settings.permissions.planning());
            if self
                .cache
                .loses_warm_prefix(&model, settings.prompt_cache_ttl())
                && !tui::select_menu_item(
                    "Switch models? The next request will rebuild the prompt cache.",
                    &[("Keep current model", false), ("Switch model", false)],
                    false,
                )?
                .is_some_and(|(option, _)| option == 1)
            {
                return Ok(prepared.report("Model unchanged.".into()));
            }
        }
        let effort_from_picker = matches!(command, Command::Model(_) | Command::ModelChoice(_))
            && choice.effort.is_some();
        let model = choice.model.as_deref().unwrap_or(&selection.model);
        let effort = &choice.effective_effort;
        let model_changed = selection.model != model;
        let effort_changed = selection.effort != *effort;
        let refreshes_client = model_changed || effort_from_picker;
        let pending = self.pending_turn_effort();
        let from_skill = pending.as_ref().is_some_and(|(_, from_skill)| *from_skill);
        let previous = pending.as_ref().map(|(level, _)| level.as_str());
        let turn_effort = if refreshes_client && !from_skill {
            if let Some(previous_effort) = previous.filter(|_| !effort_from_picker) {
                self.controls
                    .effective_effort(self.provider, model, Some(previous_effort), "high")
            } else {
                effort.clone()
            }
        } else {
            previous.unwrap_or(&selection.effort).to_owned()
        };
        if (model_changed || effort_changed || effort_from_picker && pending.is_some())
            && let Err(error) = (self.record)(
                model,
                effort,
                (from_skill || turn_effort != *effort).then_some(turn_effort.as_str()),
            )
        {
            return Ok(format!("Cannot record model selection: {error}"));
        }
        let report = self.controls.accept(choice, &mut selection);
        {
            let mut config = self.config.borrow_mut();
            config.model.clone_from(&selection.model);
            config.effort = selection.effort;
        }
        if matches!(command, Command::Effort(_)) {
            if effort_changed {
                let level = (from_skill || turn_effort != self.config.borrow().effort)
                    .then_some(turn_effort.as_str());
                self.stage_effort(level, from_skill);
            }
        } else if refreshes_client {
            if model_changed {
                self.version.set(self.version.get() + 1);
            }
            let subagent_effort = if from_skill {
                self.config.borrow().effort.clone()
            } else {
                turn_effort.clone()
            };
            self.controls
                .set_subagent_model(&selection.model, &subagent_effort);
            self.apply_turn_effort(&turn_effort, from_skill);
        }
        Ok(self.controls.complete_change(prepared, report).await)
    }

    pub(crate) fn thinking(&mut self, wanted: Option<bool>) -> Result<bool, &'static str> {
        let (model, effort) = self.selection();
        if let Some(reason) = self.controls.thinking_lock(self.provider, Some(&model)) {
            return Err(reason);
        }
        if let Some(enabled) = wanted {
            let before = self.controls.thinking();
            self.controls.set_session_thinking(enabled);
            if self.controls.thinking() != before {
                let (level, from_skill) = self.pending_turn_effort().unwrap_or((effort, false));
                self.apply_turn_effort(&level, from_skill);
            }
        }
        Ok(self.controls.thinking().enabled())
    }

    pub(crate) fn finish(self) -> SessionConfig {
        *self.active.write().expect("request model settings") = None;
        *self.pending_effort.write().expect("pending effort") = None;
        self.config.borrow().clone()
    }
}
