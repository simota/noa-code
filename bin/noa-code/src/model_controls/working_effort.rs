use super::*;

impl<'a, 'settings> Working<'a, 'settings> {
    pub(crate) fn with_turn_effort(self, effort: Option<&str>) -> Self {
        if let Some(effort) = effort {
            self.apply_turn_effort(effort, false);
        }
        self
    }

    pub(crate) fn use_skill_model<'model>(
        &self,
        candidates: impl IntoIterator<Item = &'model str>,
    ) {
        let rules = &self.controls.settings.permissions;
        if rules.planning()
            || rules.active_mode() == Some(noa_code_tools::ClaudePermissionMode::Auto)
        {
            return;
        }
        let config = self.config.borrow();
        let model = candidates
            .into_iter()
            .filter(|model| !model.eq_ignore_ascii_case("inherit"))
            .find_map(|model| {
                self.controls
                    .resolve_model(self.provider, model)
                    .ok()
                    .filter(|model| *model == config.model || !requires_explicit_model(model))
            })
            .filter(|model| *model != config.model);
        drop(config);
        if let Some(model) = model {
            *self.turn_model.write().expect("skill model") = Some(model);
            let effort = self.pending_turn_effort();
            let (level, skill) = effort.as_ref().map_or((None, false), |(level, skill)| {
                (Some(level.as_str()), *skill)
            });
            self.update_turn_requests(level, skill);
        }
    }

    pub(crate) fn apply_skill_effort(&self, effort: &str) {
        self.apply_turn_effort(effort, true);
    }

    pub(crate) async fn with_skill_efforts<F: Future>(
        &self,
        requests: tokio::sync::mpsc::Receiver<noa_code_tools::SkillEffortRequest>,
        work: F,
    ) -> F::Output {
        use crate::agent_profiles::{SKILL_EFFORT, SkillEffortSource};

        let pending = self.pending_effort.clone();
        let source: SkillEffortSource = Arc::new(move || {
            pending
                .read()
                .expect("pending effort")
                .as_ref()
                .filter(|effort| effort.from_skill)
                .and_then(|effort| effort.turn_effort.clone())
        });
        noa_code_tools::with_skill_effort_requests(
            requests,
            |level| self.record_skill_effort(level),
            |level, fork_model| self.skill_effort_value(level, fork_model),
            SKILL_EFFORT.scope(Some(source), work),
        )
        .await
    }

    pub(super) fn skill_effort_value(
        &self,
        level: Option<&str>,
        fork_model: Option<&str>,
    ) -> String {
        let config = self.request_config();
        let settings = self.controls.settings;
        let execution = settings.request_model(self.provider, &config.model, false);
        let active = settings.request_model(
            self.provider,
            &config.model,
            settings.permissions.planning(),
        );
        let pending = self.pending_turn_effort();
        let requested = level
            .filter(|level| EFFORTS.contains(level))
            .or_else(|| pending.as_ref().map(|(level, _)| level.as_str()));
        let effort = if self.provider == Backend::Anthropic
            && let Some(model) = fork_model.filter(|model| *model != "inherit")
        {
            let model = settings.subagent_model_id(model, Some(&active));
            self.controls.effective_effort(
                self.provider,
                &model,
                requested.or(Some(&config.effort)),
                &config.effort,
            )
        } else if requested.is_some() || active != execution {
            self.controls
                .effective_effort(self.provider, &active, requested, &config.effort)
        } else {
            config.effort.clone()
        };
        if EFFORTS.contains(&effort.as_str()) {
            effort
        } else {
            "high".into()
        }
    }

    fn record_skill_effort(&self, level: &str) -> io::Result<()> {
        if EFFORTS.contains(&level) {
            let config = self.config.borrow();
            (self.record)(&config.model, &config.effort, Some(level))?;
            self.apply_skill_effort(level);
        }
        Ok(())
    }

    pub(super) fn apply_turn_effort(&self, effort: &str, from_skill: bool) {
        self.update_turn_requests(Some(effort), from_skill);
    }

    fn update_turn_requests(&self, effort: Option<&str>, from_skill: bool) {
        let requested =
            effort.filter(|effort| from_skill || *effort != self.config.borrow().effort);
        self.stage_effort(requested, from_skill);
        *self.active.write().expect("request model settings") =
            Some(self.requests(&self.request_config(), requested));
    }

    pub(super) fn request_config(&self) -> SessionConfig {
        let mut config = self.config.borrow().clone();
        if let Some(model) = self.turn_model.read().expect("skill model").as_ref() {
            config.effort = self
                .controls
                .effective_effort(self.provider, model, None, "high");
            config.model.clone_from(model);
        }
        config
    }

    pub(super) fn requests(
        &self,
        config: &SessionConfig,
        turn_effort: Option<&str>,
    ) -> Arc<RequestModels> {
        let (client, fallback) = self.controls.clients_for_turn(
            self.provider,
            self.api,
            config,
            turn_effort,
            self.turn_fast,
        );
        Arc::new(RequestModels {
            client,
            fallback,
            model_version: self.version.get(),
        })
    }

    pub(super) fn stage_effort(&self, effort: Option<&str>, from_skill: bool) {
        let config = self.config.borrow();
        let pending = (effort.is_some() || self.turn_model.read().expect("skill model").is_some())
            .then(|| PendingEffort {
                requests: self.requests(&config, None),
                turn_effort: effort.map(str::to_owned),
                turn_model: self.turn_model.clone(),
                from_skill,
                subagent_model: self.controls.subagent_model.clone(),
                selection: (config.model.clone(), config.effort.clone()),
            });
        *self.pending_effort.write().expect("pending effort") = pending;
    }

    pub(super) fn pending_turn_effort(&self) -> Option<(String, bool)> {
        self.pending_effort
            .read()
            .expect("pending effort")
            .as_ref()
            .and_then(|pending| Some((pending.turn_effort.clone()?, pending.from_skill)))
    }
}
