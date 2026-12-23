use std::sync::{Arc, RwLock};

use noa_code_core::{AdvisorPairing, ModelClient, TurnEffort};

use crate::providers::Backend;
use crate::settings;

use super::SkillEffortSource;

#[derive(Clone)]
pub(crate) struct ChildSkillModel {
    backend: Backend,
    settings: Arc<settings::Settings>,
    pub(super) model: String,
    pub(super) effort: String,
    pub(super) turn: Arc<RwLock<ChildSkillTurn>>,
    pub(super) advisor_pairing: Option<AdvisorPairing>,
}

#[derive(Default)]
pub(super) struct ChildSkillTurn {
    pub(super) requested_effort: Option<String>,
    request_model: Option<(String, String)>,
}

impl ChildSkillModel {
    pub(super) fn effort_source(&self) -> SkillEffortSource {
        let turn = self.turn.clone();
        Arc::new(move || {
            turn.read()
                .expect("subagent turn effort")
                .requested_effort
                .clone()
        })
    }

    pub(crate) fn new(
        backend: Backend,
        settings: &settings::Settings,
        model: String,
        effort: String,
    ) -> Self {
        Self {
            backend,
            settings: Arc::new(settings.clone()),
            model,
            effort,
            turn: Arc::default(),
            advisor_pairing: None,
        }
    }

    pub(crate) fn with_advisor_pairing(mut self, pairing: &AdvisorPairing) -> Self {
        self.advisor_pairing = Some(pairing.clone());
        self
    }

    pub(super) fn inherit_client(&mut self, parent: &Arc<dyn ModelClient>) -> Box<dyn ModelClient> {
        if let Some(client) = parent.with_fork_effort(&self.effort, self.turn_effort()) {
            self.advisor_pairing = client.advisor_pairing();
            client
        } else {
            Box::new(parent.clone())
        }
    }

    pub(crate) fn turn_effort(&self) -> TurnEffort {
        let scope = self.clone();
        Arc::new(move |model, base| {
            let mut turn = scope.turn.write().expect("subagent turn effort");
            if turn
                .request_model
                .as_ref()
                .map(|(model, base)| (model.as_str(), base.as_str()))
                != Some((model, base))
            {
                turn.request_model = Some((model.into(), base.into()));
            }
            let requested = turn.requested_effort.clone();
            drop(turn);
            requested
                .as_deref()
                .map(|level| scope.resolve_effort(model, base, level))
        })
    }

    fn resolve_effort(&self, model: &str, base: &str, level: &str) -> String {
        if self.backend == Backend::Anthropic {
            let default = self.settings.default_model_effort(model, base);
            self.settings.effort(model, Some(level), &default)
        } else {
            level.to_owned()
        }
    }

    pub(super) fn use_effort(&self, level: Option<&str>) {
        self.turn
            .write()
            .expect("subagent turn effort")
            .requested_effort = level.map(str::to_owned);
    }

    pub(super) fn expand_effort(&self, level: Option<&str>, fork_model: Option<&str>) -> String {
        let (requested, request_model) = {
            let turn = self.turn.read().expect("subagent turn effort");
            (turn.requested_effort.clone(), turn.request_model.clone())
        };
        let (model, base) = request_model.as_ref().map_or(
            (self.model.as_str(), self.effort.as_str()),
            |(model, base)| (model.as_str(), base.as_str()),
        );
        let active = requested.as_deref().map_or_else(
            || base.to_owned(),
            |level| self.resolve_effort(model, base, level),
        );
        let level = level.filter(|level| settings::EFFORTS.contains(level));
        let effort = if self.backend == Backend::Anthropic
            && let Some(fork_model) = fork_model.filter(|model| *model != "inherit")
        {
            let model = self.settings.subagent_model_id(fork_model, Some(model));
            self.resolve_effort(&model, base, level.unwrap_or(&active))
        } else if let Some(level) = level {
            self.resolve_effort(model, base, level)
        } else {
            active
        };
        if settings::EFFORTS.contains(&effort.as_str()) {
            effort
        } else {
            "high".into()
        }
    }
}
