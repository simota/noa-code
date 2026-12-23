use std::sync::{Arc, RwLock};

use noa_code_core::ModelClient;
use serde_json::Value;

use super::Policy;
use crate::background_tasks::Tasks;
use crate::providers::{Api, Backend, requires_explicit_model};
use crate::settings::Settings;

#[derive(Clone)]
pub(crate) struct Classifier {
    pub(super) client: Arc<dyn ModelClient>,
    pub(super) model: String,
    pub(super) background: Tasks,
    pub(super) policy: Arc<Policy>,
    pub(super) context: Arc<RwLock<ReviewContext>>,
    pub(super) original_session: Option<Arc<Value>>,
}

#[derive(Default)]
pub(super) struct ReviewContext {
    pub(super) history: Value,
    pub(super) can_compact: bool,
    pub(super) recovery: CompactionRecovery,
}

#[derive(Default, PartialEq, Eq)]
pub(super) enum CompactionRecovery {
    #[default]
    Ready,
    Pending,
    Attempted,
}

impl Classifier {
    pub(crate) fn for_session(
        backend: Backend,
        api: Api,
        settings: &Settings,
        session_model: &str,
        background: Tasks,
        policy: Policy,
    ) -> Self {
        let configured = settings
            .model_environment("CLAUDE_CODE_AUTO_MODE_MODEL")
            .filter(|name| !name.trim().is_empty() && !requires_explicit_model(name));
        let model = match backend {
            Backend::Anthropic => {
                let eligible = |name: &str| {
                    !matches!(
                        name,
                        "claude-sonnet-5-5" | "claude-opus-5-5" | "claude-opus-5"
                    ) && settings.allows_model(name)
                };
                configured
                    .filter(|name| eligible(name))
                    .or_else(|| {
                        session_model
                            .starts_with("claude-sonnet-4-6")
                            .then(|| session_model.to_owned())
                    })
                    .or_else(|| {
                        settings
                            .model_environment("ANTHROPIC_DEFAULT_SONNET_MODEL")
                            .filter(|name| {
                                !name.trim().is_empty()
                                    && !requires_explicit_model(name)
                                    && eligible(name)
                            })
                    })
                    .or_else(|| eligible("claude-sonnet-5").then(|| "claude-sonnet-5".into()))
                    .unwrap_or_else(|| {
                        if requires_explicit_model(session_model) {
                            settings.main_model_id("opus")
                        } else {
                            session_model.to_owned()
                        }
                    })
            }
            Backend::Openai => configured.unwrap_or_else(|| session_model.to_owned()),
        };
        Self::new(
            backend.hook_client(api, model.clone()),
            model,
            background,
            policy,
        )
    }

    pub(crate) fn new(
        client: Box<dyn ModelClient>,
        model: String,
        background: Tasks,
        policy: Policy,
    ) -> Self {
        Self {
            client: Arc::from(client),
            model,
            background,
            policy: Arc::new(policy),
            context: Arc::default(),
            original_session: None,
        }
    }

    pub(crate) fn for_subagent(&self) -> Self {
        Self {
            context: Arc::default(),
            original_session: Some(self.original_session.clone().unwrap_or_else(|| {
                Arc::new(
                    self.context
                        .read()
                        .expect("classifier context")
                        .history
                        .clone(),
                )
            })),
            ..self.clone()
        }
    }

    pub(crate) fn request_compaction(&self) -> bool {
        let mut context = self.context.write().expect("classifier context");
        if context.can_compact && context.recovery != CompactionRecovery::Attempted {
            context.recovery = CompactionRecovery::Pending;
            true
        } else {
            false
        }
    }

    pub(crate) fn take_compaction_request(&self) -> bool {
        let mut context = self.context.write().expect("classifier context");
        if context.recovery == CompactionRecovery::Pending {
            context.recovery = CompactionRecovery::Attempted;
            true
        } else {
            false
        }
    }
}
