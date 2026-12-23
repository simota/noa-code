use std::time::Duration;

use serde_json::Value;

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("HTTP {status}: {body}")]
    Http {
        status: u16,
        body: String,
        retry_after: Option<Duration>,
    },
    #[error("transport: {0}")]
    Transport(String),
    #[error("service unavailable: {0}")]
    Unavailable(String),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("context window exceeded: {0}")]
    ContextOverflow(String),
    #[error("Budget limit reached")]
    BudgetExceeded,
}

impl ModelError {
    pub fn is_model_not_found(&self, requested: Option<&str>) -> bool {
        let Self::Http {
            status: 404, body, ..
        } = self
        else {
            return false;
        };
        let Ok(data) = serde_json::from_str::<Value>(body) else {
            return false;
        };
        let detail = &data["error"];
        if detail["type"] != "not_found_error" {
            return false;
        }
        let named_model = detail["message"].as_str().and_then(|message| {
            message
                .strip_prefix("model:")
                .map(str::trim)
                .or_else(|| message.strip_prefix("model '")?.strip_suffix("' not found"))
        });
        if let (Some(requested), Some(reported)) = (requested, named_model)
            && requested != reported
        {
            return false;
        }
        match detail["code"].as_str() {
            Some(code) => code == "model_not_found",
            None => named_model.is_some(),
        }
    }

    pub fn redact(mut self, secret: &str) -> Self {
        let detail = match &mut self {
            Self::Protocol(detail)
            | Self::Unavailable(detail)
            | Self::ContextOverflow(detail)
            | Self::Transport(detail) => detail,
            Self::Http { body, .. } => body,
            Self::BudgetExceeded => return self,
        };
        if !secret.is_empty() && detail.contains(secret) {
            *detail = detail.replace(secret, "[redacted]");
        }
        self
    }

    pub fn is_transient(&self) -> bool {
        match self {
            Self::Http { status, .. } => *status == 429 || (500..600).contains(status),
            Self::Transport(_) | Self::Unavailable(_) => true,
            Self::Protocol(_) | Self::ContextOverflow(_) | Self::BudgetExceeded => false,
        }
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Http { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
