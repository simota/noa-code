use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use noa_code_core::ModelError;
use serde_json::Value;

#[derive(Clone, Default)]
pub struct ModelAvailability(Arc<Mutex<BTreeMap<String, Option<ModelUnavailability>>>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelUnavailability {
    RequiresDataRetention,
    NotFound,
    AccessDenied,
}

impl ModelUnavailability {
    pub fn reason(self) -> &'static str {
        match self {
            Self::RequiresDataRetention => "Requires data retention in this API workspace.",
            Self::NotFound => "The API could not find this model in this workspace.",
            Self::AccessDenied => "The API request lacks access to this model.",
        }
    }
}

impl ModelAvailability {
    pub fn unavailable(&self, model: &str) -> Option<ModelUnavailability> {
        self.0
            .lock()
            .expect("Anthropic model availability")
            .get(model)
            .copied()
            .flatten()
    }

    pub(crate) fn confirmed(&self, model: &str) -> bool {
        self.0
            .lock()
            .expect("Anthropic model availability")
            .get(model)
            .is_some_and(Option::is_none)
    }

    pub fn record_response(&self, model: &str, result: Result<(), &ModelError>) {
        let problem = match result {
            Ok(()) => None,
            Err(error) if error.is_model_not_found(Some(model)) => {
                Some(ModelUnavailability::NotFound)
            }
            Err(ModelError::Http {
                status: status @ (400 | 403),
                body,
                ..
            }) => {
                let Ok(value) = serde_json::from_str::<Value>(body) else {
                    return;
                };
                let error = &value["error"];
                let problem = match (*status, error["type"].as_str(), error["message"].as_str()) {
                    (
                        400,
                        Some("invalid_request_error"),
                        Some(
                            "In order to access this model, your organization or workspace must have data retention enabled.",
                        ),
                    ) => ModelUnavailability::RequiresDataRetention,
                    (
                        403,
                        Some("permission_error"),
                        Some(
                            "Access to this model requires an access grant your request does not have.",
                        ),
                    ) => ModelUnavailability::AccessDenied,
                    _ => return,
                };
                Some(problem)
            }
            Err(_) => return,
        };
        self.0
            .lock()
            .expect("Anthropic model availability")
            .insert(model.into(), problem);
    }
}
