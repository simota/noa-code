use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

use noa_code_agent::{PromptCacheHistory, PromptCacheReply};
use noa_code_anthropic::CacheTtl;
use serde_json::{Value, json};

use crate::activity::duration;

pub(super) fn append_report(
    report: &mut String,
    history: &PromptCacheHistory,
    provider: &str,
    cache_ttl: CacheTtl,
) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|time| time.as_secs());
    append_cache_stats(report, history, provider, cache_ttl, now);
}

#[derive(Clone, Copy, Default)]
struct Prefix<'a> {
    tokens: u128,
    ttl: Option<CacheTtl>,
    reply: Option<&'a PromptCacheReply>,
}

#[derive(Default)]
struct CacheStats<'a> {
    input: u128,
    cached: u128,
    status_input: u128,
    status_cached: u128,
    misses: u64,
    written: u128,
    recached: u128,
    last_miss: Option<u64>,
    last_miss_cause: Option<&'static str>,
    last_miss_key: Option<&'static str>,
    miss_causes: BTreeMap<&'static str, u64>,
    expected_rebuilds: u64,
    last_activity: Option<(&'a PromptCacheReply, Option<CacheTtl>, u128)>,
    writes_reported: bool,
}

fn cache_stats<'a>(history: &'a PromptCacheHistory, provider: &str) -> CacheStats<'a> {
    let mut stats = CacheStats::default();
    let mut prefixes = BTreeMap::<&str, Prefix>::new();
    for reply in &history.replies {
        let tokens = &reply.tokens;
        stats.writes_reported |= tokens.cache_write_input_tokens.is_some();
        let read = u128::from(tokens.cache_read_input_tokens.unwrap_or_default());
        let written = u128::from(tokens.cache_write_input_tokens.unwrap_or_default());
        stats.status_input +=
            u128::from(tokens.input_tokens.unwrap_or_default()).max(read + written);
        stats.status_cached += read;
        stats.written += written;
        if let Some(total) = tokens
            .input_tokens
            .map(u128::from)
            .filter(|total| *total >= read + written)
            && (tokens.cache_read_input_tokens.is_some()
                || tokens.cache_write_input_tokens.is_some())
        {
            stats.input += total;
            stats.cached += read;
        }
        let model = reply.model.as_deref();
        let previous = model
            .and_then(|model| prefixes.get(model).copied())
            .unwrap_or_default();
        if written != 0 && read < previous.tokens {
            if reply.expected_rebuild {
                stats.expected_rebuilds += 1;
            } else {
                stats.misses += 1;
                stats.recached += written.min(previous.tokens - read);
                stats.last_miss = reply.started_at;
                stats.last_miss_cause = if provider == "anthropic" {
                    likely_miss_cause(previous, reply)
                } else {
                    None
                };
                stats.last_miss_key = stats
                    .last_miss_cause
                    .and_then(|cause| cause_key(cause, previous.ttl));
                if let Some(key) = stats.last_miss_key {
                    *stats.miss_causes.entry(key).or_default() += 1;
                }
            }
        }
        if read + written != 0 {
            let ttl = if written != 0 {
                tokens.one_hour_cache_write_input_tokens.map(|long| {
                    if u128::from(long) == written {
                        CacheTtl::OneHour
                    } else {
                        CacheTtl::FiveMinutes
                    }
                })
            } else {
                previous.ttl
            };
            if let Some(model) = model {
                prefixes.insert(
                    model,
                    Prefix {
                        tokens: read + written,
                        ttl,
                        reply: Some(reply),
                    },
                );
            }
            stats.last_activity = Some((reply, ttl, read + written));
        }
    }
    stats
}

fn append_cache_stats(
    report: &mut String,
    history: &PromptCacheHistory,
    provider: &str,
    cache_ttl: CacheTtl,
    now: Option<u64>,
) {
    if history.replies.is_empty() {
        return;
    }
    let CacheStats {
        input,
        cached,
        misses,
        recached,
        last_miss,
        last_miss_cause,
        expected_rebuilds,
        last_activity,
        writes_reported,
        ..
    } = cache_stats(history, provider);

    let Some((reply, ttl, _)) = last_activity else {
        report.push_str("\nPrompt cache (main): no prompt caching reported by the API");
        return;
    };
    let requests = history.replies.len();
    let plural = if requests == 1 { "" } else { "s" };
    let _ = write!(report, "\nPrompt cache (main): {requests} request{plural}");
    match (cached * 100).checked_div(input) {
        Some(percent) => {
            let _ = write!(report, " · {percent}% of input tokens from cache");
        }
        None => report.push_str(" · input share unavailable"),
    }
    let miss_label = if misses == 1 { "miss" } else { "misses" };
    let rebuild_label = if expected_rebuilds == 1 {
        "rebuild"
    } else {
        "rebuilds"
    };
    if writes_reported {
        let _ = write!(
            report,
            "\n  {misses} {miss_label} · {expected_rebuilds} expected {rebuild_label}"
        );
    } else {
        report.push_str("\n  Miss and rebuild counts unavailable");
    }
    if misses != 0 {
        let _ = write!(report, "\n  {recached} tokens re-cached");
        if let Some(age) = age(now, last_miss) {
            let _ = write!(report, " · last miss {} ago", duration(age));
        }
        if let Some(cause) = last_miss_cause {
            let _ = write!(report, "\n  Likely cause: {cause}");
        }
    }
    if history.awaiting_rebuild {
        report.push_str("\n  Cache rebuild pending after context compaction");
    } else if history
        .replies
        .last()
        .and_then(|reply| reply.model.as_deref())
        == reply.model.as_deref()
        && let Some(age) = age(now, reply.started_at)
    {
        let ttl = ttl.or_else(|| (provider == "anthropic").then_some(cache_ttl));
        if let Some((lifetime, label)) = ttl.and_then(cache_lifetime) {
            let state = if age < lifetime { "warm" } else { "cold" };
            let _ = write!(
                report,
                "\n  Estimated {state} · {label} TTL · last activity {} ago",
                duration(age)
            );
        } else {
            let _ = write!(report, "\n  Last cache activity {} ago", duration(age));
        }
    }
}

pub(crate) fn status_fields(
    history: &PromptCacheHistory,
    provider: &str,
    ttl: CacheTtl,
) -> Option<Value> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    status_fields_at(history, provider, ttl, now)
}

fn status_fields_at(
    history: &PromptCacheHistory,
    provider: &str,
    ttl: CacheTtl,
    now: u64,
) -> Option<Value> {
    let last_reply = history.replies.last()?;
    let stats = cache_stats(history, provider);
    let current = stats
        .last_activity
        .filter(|(reply, _, _)| !history.awaiting_rebuild && std::ptr::eq(*reply, last_reply));
    let lifetime = current.and_then(|(_, observed, _)| {
        observed
            .or_else(|| (provider == "anthropic").then_some(ttl))
            .and_then(cache_lifetime)
    });
    let expires = current.and_then(|(reply, _, _)| reply.started_at?.checked_add(lifetime?.0));
    let last_cause = stats.last_miss_key.map(|cause| json!({"causes":[cause]}));
    Some(json!({
        "warm":expires.is_some_and(|time| now < time),"caching_observed":stats.last_activity.is_some(),
        "ttl":lifetime.map(|(_,label)| label),"expires_at":expires,"requests":history.replies.len(),
        "misses":stats.misses,"expected_rebuilds":stats.expected_rebuilds,
        "hit_ratio":(stats.status_input != 0).then_some(stats.status_cached as f64 / stats.status_input as f64),
        "cache_write_tokens":stats.written,"miss_recache_tokens":stats.recached,
        "last_miss_at":stats.last_miss,"last_miss_cause":last_cause,"miss_causes":stats.miss_causes,
        "recache_tokens_if_cold":current.map(|(_,_,tokens)| tokens),
    }))
}

fn cause_key(cause: &str, ttl: Option<CacheTtl>) -> Option<&'static str> {
    match cause {
        "tool definitions changed" => Some("tools_changed"),
        "system prompt changed" => Some("system_prompt_changed"),
        "effort changed" => Some("effort_changed"),
        "cache TTL elapsed" if ttl == Some(CacheTtl::OneHour) => Some("ttl_expired_1h"),
        "cache TTL elapsed" if ttl == Some(CacheTtl::FiveMinutes) => Some("ttl_expired_5m"),
        _ => None,
    }
}

fn likely_miss_cause(previous: Prefix<'_>, reply: &PromptCacheReply) -> Option<&'static str> {
    let previous_reply = previous.reply?;
    if let Some((before, after)) = previous_reply.inputs.zip(reply.inputs)
        && before.scope == after.scope
    {
        if before.tools != after.tools {
            return Some("tool definitions changed");
        }
        if before.system != after.system {
            return Some("system prompt changed");
        }
    }
    if previous_reply
        .effort
        .as_deref()
        .zip(reply.effort.as_deref())
        .is_some_and(|(before, after)| before != after)
    {
        return Some("effort changed");
    }
    let (lifetime, _) = cache_lifetime(previous.ttl?)?;
    (age(reply.started_at, previous_reply.started_at)? >= lifetime).then_some("cache TTL elapsed")
}

fn cache_lifetime(ttl: CacheTtl) -> Option<(u64, &'static str)> {
    match ttl {
        CacheTtl::FiveMinutes => Some((300, "5m")),
        CacheTtl::OneHour => Some((3600, "1h")),
        CacheTtl::Disabled => None,
    }
}

fn age(now: Option<u64>, at: Option<u64>) -> Option<u64> {
    now?.checked_sub(at?)
}

#[cfg(test)]
mod tests {
    use noa_code_agent::PromptCacheInputs;
    use noa_code_core::TokenUsage;

    use super::*;

    #[test]
    fn identifies_changes_only_when_the_previous_prefix_has_comparable_evidence() {
        let inputs = PromptCacheInputs {
            scope: 1,
            tools: 1,
            system: 1,
        };
        let reply = |at, effort: &str, inputs| PromptCacheReply {
            model: Some("claude-sonnet-5-5".into()),
            effort: Some(effort.into()),
            inputs: Some(inputs),
            tokens: TokenUsage::default(),
            started_at: Some(at),
            expected_rebuild: false,
        };
        let prior = reply(100, "high", inputs);
        let previous = Prefix {
            tokens: 500,
            ttl: Some(CacheTtl::FiveMinutes),
            reply: Some(&prior),
        };
        let changed_tools = PromptCacheInputs {
            tools: 2,
            system: 2,
            ..inputs
        };
        let changed_system = PromptCacheInputs {
            system: 2,
            ..inputs
        };
        let other_scope = PromptCacheInputs {
            scope: 2,
            tools: 2,
            system: 2,
        };
        for (next, expected) in [
            (
                reply(110, "high", changed_tools),
                Some("tool definitions changed"),
            ),
            (
                reply(110, "high", changed_system),
                Some("system prompt changed"),
            ),
            (reply(110, "max", other_scope), Some("effort changed")),
            (reply(399, "high", other_scope), None),
            (reply(400, "high", other_scope), Some("cache TTL elapsed")),
        ] {
            assert_eq!(likely_miss_cause(previous, &next), expected);
        }
    }

    #[test]
    fn distinguishes_prefix_growth_misses_and_compaction_and_uses_observed_ttl() {
        let reply = |at, (input, read, write), expected_rebuild, long| PromptCacheReply {
            model: Some("claude-sonnet-5-5".into()),
            effort: None,
            inputs: None,
            tokens: TokenUsage {
                input_tokens: Some(input),
                cache_read_input_tokens: Some(read),
                cache_write_input_tokens: Some(write),
                one_hour_cache_write_input_tokens: long,
                ..TokenUsage::default()
            },
            started_at: Some(at),
            expected_rebuild,
        };
        let history = PromptCacheHistory {
            replies: vec![
                reply(1000, (1000, 0, 900), false, None),
                reply(1020, (1100, 900, 100), false, None),
                reply(1050, (1200, 100, 1000), false, None),
                reply(1070, (400, 0, 300), true, Some(300)),
                reply(1090, (450, 300, 0), false, None),
            ],
            awaiting_rebuild: false,
        };
        let status = status_fields_at(&history, "anthropic", CacheTtl::FiveMinutes, 1120).unwrap();
        assert_eq!(status["warm"], true);
        assert_eq!(status["ttl"], "1h");
        assert_eq!(status["expires_at"], 4690);
        assert_eq!(status["requests"], 5);
        assert_eq!(status["misses"], 1);
        assert_eq!(status["expected_rebuilds"], 1);
        assert_eq!(status["cache_write_tokens"], 2300);
        assert_eq!(status["miss_recache_tokens"], 900);
        assert_eq!(status["last_miss_at"], 1050);
        assert!((status["hit_ratio"].as_f64().unwrap() - 1300.0 / 4150.0).abs() < 0.001);
        let mut report = String::new();
        append_cache_stats(
            &mut report,
            &history,
            "anthropic",
            CacheTtl::FiveMinutes,
            Some(1120),
        );
        assert!(
            report.contains("5 requests · 31% of input tokens from cache"),
            "{report}"
        );
        assert!(
            report.contains(
                "1 miss · 1 expected rebuild\n  900 tokens re-cached · last miss 1m 10s ago"
            ),
            "{report}"
        );
        assert!(
            report.contains("Estimated warm · 1h TTL · last activity 30s ago"),
            "{report}"
        );

        report.clear();
        append_cache_stats(
            &mut report,
            &history,
            "anthropic",
            CacheTtl::FiveMinutes,
            Some(4690),
        );
        assert!(
            report.contains("Estimated cold · 1h TTL · last activity 1h 0m ago"),
            "{report}"
        );
    }

    #[test]
    fn waits_for_usage_and_reports_when_cache_counters_are_missing() {
        let mut report = String::new();
        let mut history = PromptCacheHistory::default();
        append_cache_stats(
            &mut report,
            &history,
            "openai",
            CacheTtl::FiveMinutes,
            Some(500),
        );
        assert!(report.is_empty());

        history.replies.push(PromptCacheReply {
            model: Some("gpt-5.5".into()),
            effort: None,
            inputs: None,
            tokens: TokenUsage {
                input_tokens: Some(100),
                ..TokenUsage::default()
            },
            started_at: Some(490),
            expected_rebuild: false,
        });
        append_cache_stats(
            &mut report,
            &history,
            "openai",
            CacheTtl::FiveMinutes,
            Some(500),
        );
        assert_eq!(
            report,
            "\nPrompt cache (main): no prompt caching reported by the API"
        );

        report.clear();
        history.replies[0].tokens.cache_read_input_tokens = Some(80);
        append_cache_stats(
            &mut report,
            &history,
            "openai",
            CacheTtl::FiveMinutes,
            Some(500),
        );
        assert!(
            report.contains("80% of input tokens from cache"),
            "{report}"
        );
        assert!(
            report.contains("Miss and rebuild counts unavailable"),
            "{report}"
        );
        assert!(report.contains("Last cache activity 10s ago"), "{report}");
    }
}
