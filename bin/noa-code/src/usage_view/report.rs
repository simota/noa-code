use std::collections::BTreeMap;
use std::fmt::Write as _;

use noa_code_agent::{PromptCacheHistory, RecordedUsage};
use noa_code_anthropic::CacheTtl;

use super::pricing::Pricing;
use super::prompt_cache;
use super::totals::{Total, counts, display_counts, dollars};
use crate::tui::safe_text;

impl Pricing {
    pub(crate) fn session_report(
        &self,
        provider: &str,
        usage: &[RecordedUsage],
        cache: &PromptCacheHistory,
        cache_ttl: CacheTtl,
    ) -> String {
        let mut report = self.report(provider, usage);
        prompt_cache::append_report(&mut report, cache, provider, cache_ttl);
        report
    }

    pub(crate) fn report(&self, provider: &str, usage: &[RecordedUsage]) -> String {
        let mut by_model: BTreeMap<_, Total> = BTreeMap::new();
        let mut session = Total::default();
        let mut duration_ms = 0u64;
        let mut untimed = 0;
        let mut advisor_calls = 0;
        for reply in usage {
            let tokens = counts(&reply.tokens);
            let price = self.price(provider, reply, tokens);
            by_model.entry(reply.model.as_deref()).or_default().add(
                tokens,
                reply.tokens.web_search_requests,
                price,
            );
            session.add(tokens, reply.tokens.web_search_requests, price);
            for advisor in reply.tokens.advisor_usage.iter() {
                let (tokens, price) = self.advisor_price(provider, advisor);
                by_model
                    .entry(Some(advisor.model.as_str()))
                    .or_default()
                    .add(tokens, None, price);
                session.add(tokens, None, price);
                advisor_calls += 1;
            }
            match reply.api_duration_ms {
                Some(ms) => duration_ms = duration_ms.saturating_add(ms),
                None => untimed += 1,
            }
        }
        let priced_entries = usage.len() + advisor_calls;
        let mut report = match session.unpriced {
            0 => format!("Estimated cost:        {}", dollars(session.nanodollars)),
            n if n == priced_entries && session.nanodollars == 0 => {
                "Estimated cost:        unavailable".into()
            }
            n => format!(
                "Estimated cost:        {} (partial, {n} unpriced)",
                dollars(session.nanodollars)
            ),
        };
        if self.0.is_some() && (priced_entries == 0 || session.unpriced < priced_entries) {
            report.push_str(" (at your organization's configured rates)");
        }
        if usage.is_empty() || untimed < usage.len() {
            let duration = if duration_ms == 0 {
                "0s".into()
            } else if duration_ms < 1000 {
                format!("{duration_ms}ms")
            } else {
                format!("{}.{:03}s", duration_ms / 1000, duration_ms % 1000)
            };
            let scope = if untimed > 0 { " (partial)" } else { "" };
            let _ = write!(report, "\nTotal duration (API):  {duration}{scope}");
        } else {
            report.push_str("\nTotal duration (API):  unavailable");
        }
        let _ = write!(
            report,
            "\nRecorded model replies: {}\nUsage:                 {}",
            usage.len(),
            display_counts(session.tokens)
        );
        if session.web_search_requests > 0 {
            let _ = write!(
                report,
                "\nWeb searches:          {}",
                session.web_search_requests
            );
        }
        if advisor_calls > 0 {
            let _ = write!(report, "\nAdvisor consultations:  {advisor_calls}");
        }
        if !by_model.is_empty() {
            report.push_str("\nUsage by model:");
            for (model, total) in by_model {
                let label = model.map_or_else(|| "Unknown model".into(), safe_text);
                let cost = if total.unpriced == 0 {
                    format!(" ({})", dollars(total.nanodollars))
                } else if total.nanodollars > 0 {
                    format!(" ({}, partial)", dollars(total.nanodollars))
                } else {
                    String::new()
                };
                let _ = write!(
                    report,
                    "\n  {label}: {}{cost}",
                    display_counts(total.tokens)
                );
            }
        }
        report
    }
}
