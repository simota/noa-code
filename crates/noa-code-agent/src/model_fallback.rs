use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use noa_code_core::{
    LocalCompaction, ModelClient, ModelError, Request, Response, StopReason, TokenUsage, Tool,
    ToolSearchCatalog,
};
use serde_json::Value;

use crate::{Agent, AgentTurn, Failure, Observer, RequestMetrics, send_attempts};

pub struct FallbackModel {
    pub model: String,
    pub client: Box<dyn ModelClient>,
}

pub struct FallbackChain {
    pub primary: String,
    pub alternatives: Vec<FallbackModel>,
    pub access: Option<AccessFallback>,
    pub refusal: Vec<RefusalFallback>,
}

pub struct RefusalFallback {
    pub from: String,
    pub category: String,
    pub fallback: FallbackModel,
}

#[derive(Clone, Default)]
pub struct AccessFallback(Arc<Mutex<BTreeSet<String>>>);

impl AccessFallback {
    pub fn refused(&self, model: &str) -> bool {
        self.0
            .lock()
            .expect("model access refusals")
            .contains(model)
    }

    pub fn refuse(&self, model: &str) {
        self.0
            .lock()
            .expect("model access refusals")
            .insert(model.to_owned());
    }
}

pub struct RequestModels {
    pub client: Box<dyn ModelClient>,
    pub fallback: Option<FallbackChain>,
    pub model_version: u64,
}

impl FallbackChain {
    pub const MAX_ALTERNATIVES: usize = 3;
}

pub struct PlanningClient {
    execution: FallbackModel,
    planning: Option<FallbackModel>,
    in_plan: Box<dyn Fn() -> bool + Send + Sync>,
}

impl PlanningClient {
    pub fn new(
        execution: FallbackModel,
        planning: Option<FallbackModel>,
        in_plan: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            execution,
            planning,
            in_plan: Box::new(in_plan),
        }
    }

    fn active(&self) -> &FallbackModel {
        self.planning
            .as_ref()
            .filter(|_| (self.in_plan)())
            .unwrap_or(&self.execution)
    }
}

#[async_trait::async_trait]
impl ModelClient for PlanningClient {
    fn selected_for_request(&self) -> Option<(&str, &dyn ModelClient)> {
        let active = self.active();
        Some((&active.model, active.client.as_ref()))
    }

    async fn send(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<Response, ModelError> {
        self.active().client.send(request, on_text).await
    }

    async fn send_with_usage(
        &self,
        request: &Request<'_>,
        on_text: &mut (dyn for<'t> FnMut(&'t str) + Send),
    ) -> Result<(Response, TokenUsage), ModelError> {
        self.active().client.send_with_usage(request, on_text).await
    }
}

impl AgentTurn<'_> {
    pub(crate) fn active_model(&self) -> Option<&str> {
        let fallback = self
            .request_models
            .as_ref()
            .map_or(&self.agent.fallback, |models| &models.fallback);
        let Some(chain) = fallback else {
            return self.primary_model.as_deref();
        };
        if let Some(index) = self.refused_to {
            return Some(&chain.refusal[index].fallback.model);
        }
        match self.selected.checked_sub(1) {
            Some(index) => Some(&chain.alternatives[index].model),
            None => self.primary_model.as_deref().or(Some(&chain.primary)),
        }
    }

    pub(crate) fn refresh_request_models(&mut self, observer: &mut dyn Observer) {
        let models = observer.request_models();
        let version = |models: &Option<Arc<RequestModels>>| {
            models.as_ref().map_or(0, |models| models.model_version)
        };
        let switched = version(&models) != version(&self.request_models);
        self.request_models = models;
        let (primary_model, _, _) = request_models(self.agent, self.request_models.as_deref());
        if switched || primary_model != self.primary_model.as_deref() {
            self.primary_model = primary_model.map(str::to_owned);
            self.selected = 0;
            self.refused_to = None;
            if let Some(model) = primary_model {
                observer.on_primary_model(model);
            }
        }
    }

    pub(crate) fn active_client(&self) -> &dyn ModelClient {
        let (_, primary, alternatives) = request_models(self.agent, self.request_models.as_deref());
        let refusal = refusal_fallbacks(self.agent, self.request_models.as_deref());
        let current = self
            .refused_to
            .map(|index| &refusal[index].fallback)
            .or_else(|| {
                self.selected
                    .checked_sub(1)
                    .map(|index| &alternatives[index])
            });
        current.map_or(primary, |model| model.client.as_ref())
    }

    pub(crate) fn local_compaction_client(&self) -> Option<LocalCompaction> {
        self.active_client().client_for_local_compaction()
    }

    pub(crate) async fn send(
        &mut self,
        (request, catalog, tools): (&Request<'_>, Option<ToolSearchCatalog<'_>>, &[&dyn Tool]),
        observer: &mut dyn Observer,
        metrics: &mut RequestMetrics,
    ) -> Result<Response, Failure> {
        self.refresh_request_models(observer);
        let (primary_model, primary, alternatives) =
            request_models(self.agent, self.request_models.as_deref());
        let chain = self
            .request_models
            .as_ref()
            .map_or(&self.agent.fallback, |models| &models.fallback)
            .as_ref();
        let access = chain.and_then(|chain| chain.access.clone());
        let refusal = refusal_fallbacks(self.agent, self.request_models.as_deref());
        observer.on_model_request();
        if let Some(access) = &access
            && self.selected == 0
            && primary_model
                .or(chain.map(|chain| chain.primary.as_str()))
                .is_some_and(|model| access.refused(model))
            && let Some(index) = alternatives
                .iter()
                .position(|candidate| !access.refused(&candidate.model))
        {
            self.selected = index + 1;
            observer.on_primary_model(&alternatives[index].model);
        }
        let observe_compaction = observer.handles_auto_compaction();
        let limit = match access {
            Some(_) => alternatives.len(),
            None => FallbackChain::MAX_ALTERNATIVES,
        };
        loop {
            let current = self
                .refused_to
                .map(|index| &refusal[index].fallback)
                .or_else(|| {
                    self.selected
                        .checked_sub(1)
                        .map(|index| &alternatives[index])
                });
            let next = alternatives
                .iter()
                .enumerate()
                .filter(|_| self.refused_to.is_none())
                .filter(|(_, candidate)| primary_model != Some(candidate.model.as_str()))
                .filter(|(_, candidate)| {
                    access
                        .as_ref()
                        .is_none_or(|access| !access.refused(&candidate.model))
                })
                .take(limit)
                .find(|(index, _)| *index >= self.selected);
            let client = current.map_or(primary, |model| model.client.as_ref());
            let local = observe_compaction
                .then(|| client.client_for_local_compaction())
                .flatten();
            let client = local.as_ref().map_or(client, |local| local.client.as_ref());
            let result = send_attempts(
                client,
                (request, catalog, tools),
                self.agent.retry,
                observer,
                next.is_some() && access.is_none(),
                metrics,
            )
            .await;
            if let Ok(response) = &result
                && response.stop == StopReason::EndTurn
                && let Some(model) = current.map(|model| model.model.as_str()).or(primary_model)
            {
                observer.prepare_prompt_suggestion(
                    (model, client),
                    request,
                    catalog,
                    &response.blocks,
                );
            }
            if let Ok(Response {
                stop: StopReason::Refusal(Some(category)),
                ..
            }) = &result
                && self.refused_to.is_none()
                && let Some(from) = self.active_model()
                && let Some(index) = refusal
                    .iter()
                    .position(|fallback| fallback.from == from && fallback.category == *category)
                && observer.switch_on_refusal(from, &refusal[index].fallback.model)
            {
                self.refused_to = Some(index);
                continue;
            }
            match (result, next) {
                (Err(failure), Some((index, next)))
                    if is_model_access_refusal(&failure.error)
                        || access.is_none() && can_switch(&failure.error) =>
                {
                    let fallback = self
                        .request_models
                        .as_ref()
                        .map_or(&self.agent.fallback, |models| &models.fallback);
                    let name = primary_model.unwrap_or_else(|| {
                        &fallback.as_ref().expect("fallback alternatives").primary
                    });
                    let from = current.map_or(name, |model| model.model.as_str());
                    match &access {
                        Some(access) => {
                            access.refuse(from);
                            observer.on_model_access_fallback(from, &next.model);
                        }
                        None => observer.on_model_fallback(from, &next.model),
                    }
                    self.selected = index + 1;
                }
                (result, _) => return result,
            }
        }
    }
}

fn request_models<'a>(
    agent: &'a Agent,
    models: Option<&'a RequestModels>,
) -> (Option<&'a str>, &'a dyn ModelClient, &'a [FallbackModel]) {
    let (base, fallback) = models.map_or((agent.client.as_ref(), &agent.fallback), |models| {
        (models.client.as_ref(), &models.fallback)
    });
    let (model, client) = base
        .selected_for_request()
        .map_or((None, base), |(model, client)| (Some(model), client));
    (
        model,
        client,
        fallback.as_ref().map_or(&[], |chain| &chain.alternatives),
    )
}

fn refusal_fallbacks<'a>(
    agent: &'a Agent,
    models: Option<&'a RequestModels>,
) -> &'a [RefusalFallback] {
    models
        .map_or(&agent.fallback, |models| &models.fallback)
        .as_ref()
        .map_or(&[], |chain| &chain.refusal)
}

pub(crate) fn switch_without_retry(error: &ModelError) -> bool {
    availability(error) == Some(Availability::Unavailable)
}

fn can_switch(error: &ModelError) -> bool {
    availability(error).is_some()
}

pub fn is_model_access_refusal(error: &ModelError) -> bool {
    let ModelError::Http { status, body, .. } = error else {
        return false;
    };
    let Ok(data) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    let mentions_model = |message: &Value| {
        message
            .as_str()
            .is_some_and(|message| message.to_ascii_lowercase().contains("model"))
    };
    let vertex = &data.get(0).unwrap_or(&data)["error"];
    if vertex.is_object() {
        return vertex.get("type").is_none()
            && matches!(
                (*status, vertex["status"].as_str()),
                (403, Some("PERMISSION_DENIED")) | (404, Some("NOT_FOUND"))
            )
            && mentions_model(&vertex["message"]);
    }
    let message = data
        .get("message")
        .or_else(|| data.get("Message"))
        .unwrap_or(&Value::Null);
    match *status {
        403 | 404 => mentions_model(message),
        400 => message
            .as_str()
            .is_some_and(|message| message.contains("model identifier is invalid")),
        _ => false,
    }
}

#[derive(PartialEq, Eq)]
enum Availability {
    Unavailable,
    ServerError,
}

fn availability(error: &ModelError) -> Option<Availability> {
    match error {
        ModelError::Unavailable(detail) => match detail.split_once(':')?.0 {
            "overloaded_error" => Some(Availability::Unavailable),
            "api_error" => Some(Availability::ServerError),
            _ => None,
        },
        error if error.is_model_not_found(None) => Some(Availability::Unavailable),
        ModelError::Http { status, body, .. } => {
            let data: Value = serde_json::from_str(body).ok()?;
            let detail = &data["error"];
            let kind = detail["type"].as_str()?;
            let code = detail["code"].as_str();
            match (*status, kind, code) {
                (503 | 529, "overloaded_error", None) => Some(Availability::Unavailable),
                (500 | 502 | 503, "api_error", None) => Some(Availability::ServerError),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_cloud_model_refusals_count_as_access_refusals() {
        for (status, body, refused) in [
            (
                403,
                json!({"message":"You don't have access to the model with the specified model ID."}),
                true,
            ),
            (
                404,
                json!({"message":"Model use case details have not been submitted for this account."}),
                true,
            ),
            (
                400,
                json!({"message":"The provided model identifier is invalid."}),
                true,
            ),
            (
                404,
                json!({"error":{"code":404,"status":"NOT_FOUND","message":"Publisher Model `projects/p/locations/global/publishers/anthropic/models/claude-opus-5-5` was not found or your project does not have access to it."}}),
                true,
            ),
            (
                403,
                json!([{"error":{"code":403,"status":"PERMISSION_DENIED","message":"Permission denied on publisher model claude-opus-5-5."}}]),
                true,
            ),
            (
                403,
                json!({"message":"The security token included in the request is invalid."}),
                false,
            ),
            (
                403,
                json!({"error":{"code":403,"status":"PERMISSION_DENIED","message":"Permission 'aiplatform.endpoints.predict' denied on resource."}}),
                false,
            ),
            (
                403,
                json!({"type":"error","error":{"type":"permission_error","message":"model access denied by policy"}}),
                false,
            ),
            (
                404,
                json!({"type":"error","error":{"type":"not_found_error","message":"model: retired"}}),
                false,
            ),
            (500, json!({"message":"Model is unavailable."}), false),
        ] {
            let error = ModelError::Http {
                status,
                body: body.to_string(),
                retry_after: None,
            };
            assert_eq!(is_model_access_refusal(&error), refused, "{error}");
        }
        assert!(!is_model_access_refusal(&ModelError::Transport(
            "model unreachable".into()
        )));
    }

    #[test]
    fn only_availability_failures_can_switch_models() {
        for (status, kind, code, message, switches) in [
            (529, "overloaded_error", None, "busy", true),
            (500, "api_error", None, "server error", true),
            (404, "not_found_error", None, "model: retired", true),
            (
                404,
                "not_found_error",
                None,
                "model 'retired' not found",
                true,
            ),
            (404, "not_found_error", None, "route not found", false),
            (
                404,
                "not_found_error",
                Some("thread_not_found"),
                "thread",
                false,
            ),
            (
                529,
                "overloaded_error",
                Some("compaction_unavailable"),
                "compact",
                false,
            ),
            (401, "authentication_error", None, "unauthenticated", false),
            (402, "billing_error", None, "billing", false),
            (403, "permission_error", None, "policy", false),
            (413, "request_too_large", None, "too large", false),
            (429, "rate_limit_error", None, "too fast", false),
            (504, "timeout_error", None, "timeout", false),
        ] {
            let error = ModelError::Http {
                status,
                body: json!({"error":{"type":kind,"code":code,"message":message}}).to_string(),
                retry_after: None,
            };
            assert_eq!(can_switch(&error), switches, "{error}");
        }
        for error in [
            ModelError::Unavailable("rate_limit_error: too fast".into()),
            ModelError::Transport("closed".into()),
            ModelError::ContextOverflow("long prompt".into()),
        ] {
            assert!(!can_switch(&error), "{error}");
        }
    }
}
