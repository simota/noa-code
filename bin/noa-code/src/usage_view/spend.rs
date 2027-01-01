use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use noa_code_agent::RecordedUsage;
use serde_json::{Value, json};

use super::pricing::Pricing;
use super::totals::{Total, counts, usd};

#[derive(Clone, Default)]
pub struct Spend(Arc<Mutex<SpendState>>);

impl Spend {
    pub fn with_limit(limit: Option<f64>) -> Self {
        Self(Arc::new(Mutex::new(SpendState {
            limit,
            ..SpendState::default()
        })))
    }

    pub fn restore(&self, usage: &[RecordedUsage]) {
        let mut state = self.0.lock().expect("cost estimates");
        for reply in usage {
            state.add(reply);
        }
    }

    pub(crate) fn configure_pricing(&self, pricing: Pricing) {
        self.0.lock().expect("cost estimates").pricing = pricing;
    }

    pub(crate) fn pricing(&self) -> Pricing {
        self.0.lock().expect("cost estimates").pricing.clone()
    }

    pub fn record(&self, usage: &RecordedUsage) -> bool {
        let mut state = self.0.lock().expect("cost estimates");
        let already_exhausted = state.exhausted();
        let charge = state.add(usage);
        state.current = state.current.saturating_add(charge);
        !already_exhausted && state.exhausted()
    }

    pub fn exhausted(&self) -> bool {
        self.0.lock().expect("cost estimates").exhausted()
    }

    pub(crate) fn total_usd(&self) -> f64 {
        usd(self.0.lock().expect("cost estimates").total)
    }

    pub fn reset(&self) {
        let mut state = self.0.lock().expect("cost estimates");
        *state = SpendState {
            limit: state.limit,
            pricing: state.pricing.clone(),
            ..SpendState::default()
        };
    }

    pub fn result(&self) -> (f64, Value) {
        let state = self.0.lock().expect("cost estimates");
        let by_model = state
            .by_model
            .iter()
            .map(|(model, total)| {
                let [input, output, read, write] = total.tokens;
                (
                    model.clone(),
                    json!({
                        "inputTokens": input,
                        "outputTokens": output,
                        "cacheReadInputTokens": read,
                        "cacheCreationInputTokens": write,
                        "webSearchRequests": total.web_search_requests,
                        "costUSD": usd(total.nanodollars),
                        "costBasis": if total.unpriced == 0 { total.cost_basis } else { "unknown" },
                    }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        (usd(state.total), Value::Object(by_model))
    }
}

#[derive(Default)]
struct SpendState {
    limit: Option<f64>,
    current: u128,
    total: u128,
    by_model: BTreeMap<String, Total>,
    pricing: Pricing,
}

impl SpendState {
    pub(super) fn exhausted(&self) -> bool {
        self.limit.is_some_and(|limit| usd(self.current) >= limit)
    }

    pub(super) fn add(&mut self, reply: &RecordedUsage) -> u128 {
        let tokens = counts(&reply.tokens);
        let charge = self.pricing.price("anthropic", reply, tokens);
        if let Some(model) = &reply.model {
            self.by_model.entry(model.clone()).or_default().add(
                tokens,
                reply.tokens.web_search_requests,
                charge,
            );
        }
        let mut charge = charge.map_or(0, |charge| charge.nanodollars);
        for advisor in reply.tokens.advisor_usage.iter() {
            let (tokens, price) = self.pricing.advisor_price("anthropic", advisor);
            self.by_model
                .entry(advisor.model.clone())
                .or_default()
                .add(tokens, None, price);
            charge = charge.saturating_add(price.map_or(0, |price| price.nanodollars));
        }
        self.total = self.total.saturating_add(charge);
        charge
    }
}

#[derive(Clone, Default)]
pub(crate) struct StatusCost {
    total: Total,
    requests: u64,
    duration: u64,
}

impl StatusCost {
    pub(crate) fn new(pricing: &Pricing, provider: &str, usage: &[RecordedUsage]) -> Self {
        let mut cost = Self::default();
        for request in usage {
            cost.record(pricing, provider, request);
        }
        cost
    }

    pub(crate) fn record(&mut self, pricing: &Pricing, provider: &str, request: &RecordedUsage) {
        self.requests = self.requests.saturating_add(1);
        let tokens = counts(&request.tokens);
        self.total.add(
            tokens,
            request.tokens.web_search_requests,
            pricing.price(provider, request, tokens),
        );
        for advisor in request.tokens.advisor_usage.iter() {
            let (tokens, price) = pricing.advisor_price(provider, advisor);
            self.total.add(tokens, None, price);
        }
        self.duration = self
            .duration
            .saturating_add(request.api_duration_ms.unwrap_or(0));
    }

    pub(crate) fn value(&self) -> Value {
        let [fresh, output, read, write] = self.total.tokens;
        json!({
            "total_cost_usd": usd(self.total.nanodollars),
            "total_api_duration_ms": self.duration,
            "total_input_tokens": fresh.saturating_add(read).saturating_add(write),
            "total_output_tokens": output,
            "requests": self.requests,
            "unpriced": self.total.unpriced,
        })
    }
}

const COST_WARNING_USD: f64 = 5.0;

pub(crate) fn cost_warning(before: f64, after: f64) -> Option<String> {
    (before < COST_WARNING_USD && after >= COST_WARNING_USD).then(|| {
        format!("This session has spent ${after:.2} on the API. Run /cost to see the breakdown.")
    })
}

pub fn parse_budget(value: &str) -> Result<f64, &'static str> {
    value
        .parse::<f64>()
        .ok()
        .filter(|amount| amount.is_finite() && *amount > 0.0)
        .ok_or("--max-budget-usd must be a number greater than 0")
}
