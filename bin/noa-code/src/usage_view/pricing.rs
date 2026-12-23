use std::collections::BTreeMap;
use std::sync::Arc;

use noa_code_agent::RecordedUsage;
use noa_code_core::{AdvisorUsage, TokenUsage, WebSearchPricing};
use serde_json::Value;

use super::rates::{builtin_model_id, list_price};
use super::totals::{Charge, counts, usd};

#[derive(Clone, Default)]
pub(crate) struct Pricing(pub(super) Option<Arc<ManagedPrices>>);

impl Pricing {
    pub(crate) fn model_switch_cache_write(
        &self,
        provider: &str,
        model: &str,
        count: u64,
        one_hour: bool,
    ) -> (f64, &'static str) {
        let charge = |model: &str| {
            let usage = TokenUsage {
                input_tokens: Some(count),
                output_tokens: Some(0),
                cache_write_input_tokens: Some(count),
                one_hour_cache_write_input_tokens: one_hour.then_some(count),
                ..TokenUsage::default()
            };
            let reply = RecordedUsage {
                model: Some(model.into()),
                tokens: usage,
                api_duration_ms: None,
                activity: None,
                effort: None,
            };
            self.price(provider, &reply, counts(&reply.tokens))
        };
        match charge(model) {
            Some(rate) => (
                usd(rate.nanodollars),
                if rate.basis == "managed" {
                    "configured"
                } else {
                    "catalog"
                },
            ),
            None => (
                charge(noa_code_anthropic::DEFAULT_MODEL).map_or(0.0, |rate| usd(rate.nanodollars)),
                "default",
            ),
        }
    }

    pub(crate) fn from_managed(value: &Value) -> Self {
        let multiplier = value["multiplier"]
            .as_f64()
            .filter(|value| *value > 0.0 && *value <= 10.0);
        let overrides: BTreeMap<_, _> = value["overrides"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(model, row)| {
                let rate = |key: &str| {
                    row[key]
                        .as_f64()
                        .filter(|rate| (0.0..=10_000.0).contains(rate))
                };
                Some((
                    model.clone(),
                    [
                        rate("input")?,
                        rate("output")?,
                        rate("cacheRead")?,
                        rate("cacheWrite")?,
                    ],
                ))
            })
            .collect();
        if multiplier.is_none() && overrides.is_empty() {
            return Self::default();
        }
        let mut builtins = BTreeMap::new();
        for (id, rates) in &overrides {
            if let Some(model) = builtin_model_id(id) {
                if id == model {
                    builtins.insert(model.to_owned(), *rates);
                } else {
                    builtins.entry(model.to_owned()).or_insert(*rates);
                }
            }
        }
        Self(Some(Arc::new(ManagedPrices {
            multiplier,
            overrides,
            builtins,
        })))
    }

    pub(crate) fn request_cost(&self, model: &str, usage: &TokenUsage) -> f64 {
        let tokens = counts(usage);
        self.token_price("anthropic", Some(model), usage, tokens)
            .map_or(0.0, |charge| charge.nanodollars as f64 / 1_000_000_000.0)
    }

    pub(super) fn price(
        &self,
        provider: &str,
        reply: &RecordedUsage,
        tokens: [u64; 4],
    ) -> Option<Charge> {
        let token_charge =
            self.token_price(provider, reply.model.as_deref(), &reply.tokens, tokens);
        let search_count = reply.tokens.web_search_requests.unwrap_or_default();
        let search_fee = match (search_count, reply.tokens.web_search_pricing) {
            (0, _) => Some(0),
            (count, Some(WebSearchPricing::ClaudeApi | WebSearchPricing::VertexAi)) => {
                // https://platform.claude.com/docs/en/agents-and-tools/tool-use/web-search-tool#usage-and-pricing
                // https://cloud.google.com/model-garden/partner-models/pricing?hl=en
                Some(u128::from(count) * 10_000_000)
            }
            (_, None) => None,
        };
        match (token_charge, search_fee) {
            (Some(tokens), Some(fee)) => Some(Charge {
                nanodollars: tokens.nanodollars.saturating_add(fee),
                basis: tokens.basis,
            }),
            (Some(tokens), None) => Some(Charge {
                basis: "unknown",
                ..tokens
            }),
            (None, Some(fee)) if fee > 0 => Some(Charge {
                nanodollars: fee,
                basis: "unknown",
            }),
            _ => None,
        }
    }

    fn token_price(
        &self,
        provider: &str,
        model: Option<&str>,
        usage: &TokenUsage,
        tokens: [u64; 4],
    ) -> Option<Charge> {
        let prompt = usage.input_tokens?;
        usage.output_tokens?;
        let [_, _, read, write] = tokens;
        prompt.checked_sub(read)?.checked_sub(write)?;
        let model = model?;
        let managed = self.0.as_deref();
        let multiplier = managed.and_then(|pricing| pricing.multiplier);
        if let Some(rates) = managed.and_then(|pricing| {
            pricing
                .overrides
                .get(model)
                .or_else(|| pricing.builtins.get(builtin_model_id(model)?))
        }) {
            let usd_per_million: f64 = tokens
                .into_iter()
                .zip(rates)
                .map(|(count, rate)| count as f64 * rate)
                .sum();
            return Some(Charge {
                nanodollars: (usd_per_million * 1000.0 * multiplier.unwrap_or(1.0)).round() as u128,
                basis: "managed",
            });
        }
        let list = list_price(provider, model, usage, tokens, prompt)?;
        Some(match multiplier {
            Some(multiplier) => Charge {
                nanodollars: (list as f64 * multiplier).round() as u128,
                basis: "managed",
            },
            None => Charge {
                nanodollars: list,
                basis: "list",
            },
        })
    }

    pub(super) fn advisor_price(
        &self,
        provider: &str,
        advisor: &AdvisorUsage,
    ) -> ([u64; 4], Option<Charge>) {
        let tokens = [
            advisor.input_tokens,
            advisor.output_tokens,
            advisor.cache_read_input_tokens,
            advisor.cache_write_input_tokens,
        ];
        let usage = TokenUsage {
            input_tokens: advisor
                .input_tokens
                .checked_add(advisor.cache_read_input_tokens)
                .and_then(|input| input.checked_add(advisor.cache_write_input_tokens)),
            output_tokens: Some(advisor.output_tokens),
            one_hour_cache_write_input_tokens: advisor.one_hour_cache_write_input_tokens,
            ..TokenUsage::default()
        };
        let model = advisor.model.as_str();
        let price = self
            .token_price(provider, Some(model), &usage, tokens)
            .or_else(|| {
                let canonical = crate::settings::canonical_id(model);
                self.token_price(
                    provider,
                    (canonical != model).then_some(canonical),
                    &usage,
                    tokens,
                )
            });
        (tokens, price)
    }
}

pub(super) struct ManagedPrices {
    multiplier: Option<f64>,
    overrides: BTreeMap<String, [f64; 4]>,
    builtins: BTreeMap<String, [f64; 4]>,
}
