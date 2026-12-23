use super::*;

#[derive(Clone)]
pub struct CompactionControls {
    pub(super) launch: Option<CompactionWindow>,
    pub(super) allowed: bool,
    pub(super) personal: Arc<RwLock<BTreeMap<String, CompactionWindow>>>,
}

impl CompactionControls {
    pub(crate) fn enabled(&self, settings: &Settings) -> bool {
        self.allowed && settings.auto_compaction_enabled()
    }

    fn effective(
        &self,
        settings: &Settings,
        model: &str,
        upper_bound: Option<u32>,
    ) -> AutoCompaction {
        let personal = self
            .personal
            .read()
            .expect("personal compaction windows")
            .get(canonical_id(model))
            .copied();
        settings.auto_compaction(model, self.launch, personal, upper_bound)
    }

    pub(super) fn client_mode(
        &self,
        settings: &Settings,
        model: &str,
        upper_bound: Option<u32>,
    ) -> ClientCompaction {
        if !self.enabled(settings) {
            return ClientCompaction::Off;
        }
        let window = self.effective(settings, model, upper_bound);
        let trigger = window.input_threshold();
        if !window.explicit_window && settings.compact_only_on_overflow(model) {
            ClientCompaction::OnOverflow
        } else if trigger < MIN_SERVER_COMPACTION_TOKENS {
            ClientCompaction::Local(trigger)
        } else {
            ClientCompaction::Automatic(Some(trigger))
        }
    }

    pub fn subagent_mode(
        &self,
        settings: &Settings,
        model: &str,
        upper_bound: Option<u32>,
    ) -> ClientCompaction {
        let model_id = canonical_id(model);
        let capable = !model_id.starts_with("claude-")
            || [
                "claude-fable-",
                "claude-mythos-",
                "claude-opus-5",
                "claude-opus-4-8",
                "claude-opus-4-7",
                "claude-opus-4-6",
                "claude-sonnet-5",
                "claude-sonnet-4-6",
                "claude-haiku-5",
            ]
            .iter()
            .any(|prefix| model_id.starts_with(prefix));
        let mode = self.client_mode(settings, model, upper_bound);
        if capable || settings.compact_only_on_overflow(model) {
            mode
        } else {
            ClientCompaction::Off
        }
    }
}

impl<'a> Controls<'a> {
    pub fn with_auto_compaction(mut self, window: Option<CompactionWindow>, allowed: bool) -> Self {
        self.compaction.launch = window;
        self.compaction.allowed = allowed;
        self
    }

    pub(super) fn auto_compaction(&self, model: &str) -> AutoCompaction {
        self.compaction.effective(self.settings, model, None)
    }

    pub(crate) fn compact_only_on_overflow(&self, provider: Backend, model: &str) -> bool {
        provider == Backend::Anthropic
            && self.compaction.client_mode(self.settings, model, None)
                == ClientCompaction::OnOverflow
    }

    pub(crate) fn warn_active_context_window(&self, provider: Backend, selection: &str) {
        let _ = self.report_active_context_window(provider, selection, false);
    }

    pub(super) fn report_active_context_window(
        &self,
        provider: Backend,
        selection: &str,
        model_changed: bool,
    ) -> Option<String> {
        let diagnostics = self.model_diagnostics.as_ref()?;
        if provider == Backend::Anthropic && self.compaction.enabled(self.settings) {
            let model = self.settings.request_model(
                provider,
                selection,
                self.settings.permissions.planning(),
            );
            let window = self.auto_compaction(&model);
            if model_changed
                && let Some(assumed) = self.settings.assumed_context_window(&model, &window)
                && let Some(summary) = diagnostics.selected_assumed_context_window(&model, assumed)
            {
                return Some(summary);
            }
            self.warn_context_window(&model, &window);
        }
        None
    }

    fn warn_context_window(&self, model: &str, window: &AutoCompaction) {
        if let Some(diagnostics) = &self.model_diagnostics {
            if let Some(assumed) = self.settings.assumed_context_window(model, window) {
                diagnostics.assumed_context_window(
                    model,
                    assumed,
                    self.settings.model_typo_suggestion(model),
                );
            }
            if let Some(unknown) = self.settings.unenforced_200k_limit(model, window) {
                diagnostics.unenforced_200k_limit(model, unknown);
            }
        }
    }

    pub fn context_window(&self, backend: Backend, selection: &str) -> crate::context_view::Window {
        let model =
            self.settings
                .request_model(backend, selection, self.settings.permissions.planning());
        let (window, threshold) = if backend == Backend::Anthropic {
            let size = self.auto_compaction(&model);
            if self.compaction.enabled(self.settings) {
                self.warn_context_window(&model, &size);
                (size.window, Some(size.sdk_trigger))
            } else if size.explicit_window {
                (size.window, None)
            } else {
                (self.settings.model_context_window(&model), None)
            }
        } else {
            (self.settings.model_context_window(&model), None)
        };
        (model.into_owned(), window, threshold)
    }

    pub fn set_auto_compact_window(
        &mut self,
        current: &SelectedModel,
        window: CompactionWindow,
    ) -> String {
        let model = self.settings.request_model(
            current.backend,
            &current.model,
            self.settings.permissions.planning(),
        );
        self.compaction
            .personal
            .write()
            .expect("personal compaction windows")
            .insert(canonical_id(&model).into(), window);
        let saved = self
            .personal
            .ok_or_else(|| io::Error::other("no personal settings directory"))
            .and_then(|user| self.settings.save_auto_compact_window(user, &model, window));
        let mut report = format!(
            "Auto-compact window for {} set to {window}",
            tui::safe_text(&model)
        );
        if let Err(error) = saved {
            report.push_str(&format!(
                "\nCannot save the window for new sessions: {error}"
            ));
        }
        let effective = self.auto_compaction(&model);
        if self.compaction.enabled(self.settings) {
            self.warn_context_window(&model, &effective);
        }
        report.push_str(&format!("\nEffective window: {} tokens", effective.window));
        report
    }
}
