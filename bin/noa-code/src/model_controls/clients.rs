use super::*;

impl<'a> Controls<'a> {
    pub(super) fn client(
        &self,
        provider: Backend,
        api: &Api,
        model: String,
        effort: String,
        compaction: bool,
        fast: FastPreference,
    ) -> Box<dyn ModelClient> {
        let compaction = if !compaction || self.settings.compaction_disabled() {
            ClientCompaction::Off
        } else if provider == Backend::Anthropic {
            self.compaction.client_mode(self.settings, &model, None)
        } else {
            ClientCompaction::Automatic(None)
        };
        let fast = fast
            .applies(provider, self.settings.model_behavior_reference(&model))
            .then(|| self.fast_cooldown.clone());
        let client = provider.compacting_client(
            api.clone(),
            model,
            effort,
            compaction,
            self.thinking(),
            (self.settings.prompt_cache_ttl(), fast),
        );
        Box::new(Arc::<dyn ModelClient>::from(client))
    }

    pub(super) fn fallback(
        &self,
        provider: Backend,
        api: &Api,
        config: &SessionConfig,
        turn_effort: Option<&str>,
        fast: FastPreference,
    ) -> Option<FallbackChain> {
        if provider != Backend::Anthropic {
            return None;
        }
        let configured = self
            .settings
            .fallback_models(self.fallback_flag, &config.model);
        let access = self
            .model_access
            .as_ref()
            .filter(|_| {
                configured.is_empty() && !crate::model_access::fallback_disabled(self.settings)
            })
            .filter(|_| api.model_access_scope().is_some())
            .and_then(|plan| Some((plan.fallbacks_after(&config.model)?, plan.refused.clone())));
        let (models, access) = match access {
            Some((models, refused)) => (models.to_vec(), Some(refused)),
            None => (configured, None),
        };
        let fallback_model = |model: String| {
            let effort = self.effective_effort(provider, &model, turn_effort, "high");
            let client = self.client(
                provider,
                api,
                model.clone(),
                effort,
                config.compaction,
                fast,
            );
            FallbackModel { model, client }
        };
        let alternatives: Vec<_> = models.into_iter().map(fallback_model).collect();
        let mut refusal = Vec::new();
        for planning in [false, true] {
            let from = self
                .settings
                .request_model(provider, &config.model, planning);
            if refusal
                .iter()
                .any(|fallback: &RefusalFallback| fallback.from == *from)
            {
                continue;
            }
            for (category, model) in self.settings.refusal_fallbacks(&from) {
                refusal.push(RefusalFallback {
                    from: from.clone().into_owned(),
                    category: category.into(),
                    fallback: fallback_model(model),
                });
            }
        }
        (!alternatives.is_empty() || !refusal.is_empty()).then(|| FallbackChain {
            primary: config.model.clone(),
            alternatives,
            access,
            refusal,
        })
    }

    pub fn clients(
        &self,
        provider: Backend,
        api: &Api,
        config: &SessionConfig,
    ) -> (Box<dyn ModelClient>, Option<FallbackChain>) {
        self.clients_for_turn(provider, api, config, None, self.fast_preference())
    }

    pub(crate) fn clients_for_turn(
        &self,
        provider: Backend,
        api: &Api,
        config: &SessionConfig,
        turn_effort: Option<&str>,
        fast: FastPreference,
    ) -> (Box<dyn ModelClient>, Option<FallbackChain>) {
        if config.compaction {
            self.warn_active_context_window(provider, &config.model);
        }
        let execution = self.settings.request_model(provider, &config.model, false);
        let planned = self.settings.request_model(provider, &config.model, true);
        let build = |model: &str, effort: String| {
            self.client(
                provider,
                api,
                model.to_owned(),
                effort,
                config.compaction,
                fast,
            )
        };
        let execution_effort = match turn_effort {
            Some(effort) => {
                self.effective_effort(provider, &execution, Some(effort), &config.effort)
            }
            None => config.effort.clone(),
        };
        let client = build(&execution, execution_effort);
        let planning = (planned != execution).then(|| {
            let effort = self.effective_effort(provider, &planned, turn_effort, &config.effort);
            FallbackModel {
                client: build(&planned, effort),
                model: planned.into_owned(),
            }
        });
        let rules = self.settings.permissions.clone();
        let client = Box::new(PlanningClient::new(
            FallbackModel {
                model: execution.into_owned(),
                client,
            },
            planning,
            move || rules.planning(),
        ));
        (
            client,
            self.fallback(provider, api, config, turn_effort, fast),
        )
    }
}
