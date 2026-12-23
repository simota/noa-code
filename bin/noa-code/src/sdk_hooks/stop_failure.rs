use noa_code_agent::{Interrupt, StopFailure};
use noa_code_core::ModelError;
use noa_code_tools::hooks;
use serde_json::{Value, json};

use super::STOP_FAILURE;
use super::tool_dispatch::ToolHookAnswer;
use super::tool_hooks::ToolHooks;

pub(crate) fn failure_kind(error: &ModelError) -> &'static str {
    match error {
        ModelError::Http { status, body, .. } => {
            let response: Value = serde_json::from_str(body).unwrap_or(Value::Null);
            let details = &response["error"];
            [
                &details["details"]["error_code"],
                &details["code"],
                &details["type"],
            ]
            .into_iter()
            .filter_map(Value::as_str)
            .find_map(api_error_kind)
            .unwrap_or(match status {
                400 | 403 | 409 | 413 | 422 => "invalid_request",
                401 => "authentication_failed",
                402 => "billing_error",
                404 => "model_not_found",
                429 => "rate_limit",
                500..=599 => "server_error",
                _ => "unknown",
            })
        }
        ModelError::Unavailable(detail) | ModelError::Protocol(detail) => detail
            .strip_prefix("OpenAI response failed: ")
            .unwrap_or(detail)
            .split_once(':')
            .and_then(|(code, _)| api_error_kind(code))
            .unwrap_or(if matches!(error, ModelError::Unavailable(_)) {
                "server_error"
            } else {
                "unknown"
            }),
        ModelError::ContextOverflow(_) => "invalid_request",
        ModelError::BudgetExceeded => "billing_error",
        ModelError::Transport(_) => "unknown",
    }
}

fn api_error_kind(code: &str) -> Option<&'static str> {
    Some(match code {
        "rate_limit" | "rate_limit_error" | "rate_limit_exceeded" => "rate_limit",
        "authentication_failed" | "authentication_error" | "invalid_api_key" => {
            "authentication_failed"
        }
        "oauth_org_not_allowed" => "oauth_org_not_allowed",
        "account_on_hold" => "account_on_hold",
        "billing_error" | "insufficient_quota" | "enforced_spend_limit_reached" => "billing_error",
        "invalid_request" | "invalid_request_error" | "request_too_large" => "invalid_request",
        "model_not_found" => "model_not_found",
        "server_error" | "api_error" | "overloaded_error" | "timeout_error" => "server_error",
        "max_output_tokens" => "max_output_tokens",
        "cloud_credential_error" => "cloud_credential_error",
        _ => return None,
    })
}

pub(crate) async fn stop_failure(
    hooks: Option<&ToolHooks>,
    failure: StopFailure<'_>,
    interrupt: Option<&Interrupt>,
) {
    if let Some(hooks) = hooks {
        hooks.stop_failure(failure, interrupt).await;
    }
}

impl ToolHooks {
    pub(super) async fn stop_failure(
        &self,
        failure: StopFailure<'_>,
        interrupt: Option<&Interrupt>,
    ) {
        let (kind, details) = match failure {
            StopFailure::Request(failure) => (failure_kind(&failure.error), failure.to_string()),
            StopFailure::ContextLimit => {
                ("invalid_request", "Model context window exceeded".into())
            }
            StopFailure::MaxTokens => ("max_output_tokens", "Maximum output tokens reached".into()),
        };
        let callbacks: Vec<_> = self
            .hooks
            .stop_failure
            .iter()
            .filter(|callback| {
                callback
                    .matcher
                    .as_deref()
                    .is_none_or(|matcher| hooks::matches_error_event(matcher, kind))
            })
            .collect();
        if callbacks.is_empty()
            && self
                .directories
                .turn_hooks(STOP_FAILURE, kind)
                .next()
                .is_none()
        {
            return;
        }
        let mut input = self.base_input(STOP_FAILURE);
        input["error"] = json!(kind);
        input["last_assistant_message"] = json!(format!("API Error: {details}"));
        input["error_details"] = json!(details);
        let answers = self
            .invoke_turn_hooks(STOP_FAILURE, kind, callbacks.into_iter(), &input, interrupt)
            .await;
        for answer in answers {
            if let ToolHookAnswer::Warning { notice, .. } = answer {
                self.emit_notice(notice);
            }
        }
    }
}
