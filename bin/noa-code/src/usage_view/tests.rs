#[test]
fn the_cost_warning_appears_once_when_spend_crosses_the_threshold() {
    assert_eq!(super::cost_warning(1.0, 4.99), None);
    assert_eq!(
        super::cost_warning(4.5, 5.25).as_deref(),
        Some("This session has spent $5.25 on the API. Run /cost to see the breakdown.")
    );
    assert_eq!(super::cost_warning(5.25, 9.0), None);
}

use super::*;
use noa_code_agent::RecordedUsage;
use noa_code_anthropic::{GatewayUsage, GatewayUsageStatus, RateLimitWindow, RateLimits};
use noa_code_core::{InferenceGeo, TokenUsage, WebSearchPricing};
use serde_json::json;

#[test]
fn failed_account_usage_labels_last_known_values_and_hides_expired_windows() {
    let account = AccountUsage {
        limits: RateLimits::default(),
        gateway: GatewayUsageStatus::Unavailable {
            rate_limited: true,
            last_known: Some((
                GatewayUsage::Capped(
                    RateLimitWindow {
                        used_percentage: 42.0,
                        resets_at: 200,
                    },
                    None,
                ),
                std::time::Duration::from_secs(120),
            )),
        },
    };
    let report = account.report_at(100, true);
    assert!(report.contains("42.0% used"));
    assert!(report.contains("Showing last-known usage · 2m 0s old."));
    assert_eq!(
        account.report_at(200, true),
        "Account usage requests are rate-limited."
    );
}

#[test]
fn usage_report_shows_active_windows_and_estimated_spend_on_both_displays() {
    let window = |used_percentage, resets_at| {
        Some(RateLimitWindow {
            used_percentage,
            resets_at,
        })
    };
    let account = AccountUsage {
        limits: RateLimits {
            five_hour: window(25.0, 3_700),
            seven_day: window(65.0, 100),
            spend_limit: window(101.2, 200),
            spend_details: Some(noa_code_anthropic::SpendLimitDetails {
                used_usd: 506.0,
                limit_usd: 500.0,
                period: "monthly",
            }),
        },
        gateway: GatewayUsageStatus::Unsupported,
    };
    let plain = account.report_at(100, false);
    assert_eq!(
        plain,
        "Usage limits\n5-hour      25.0% used · resets in 1h 0m\nSpend limit 101.2% used · resets in 1m 40s\n  Estimated spend this month $506.00 / $500.00"
    );
    let rich = account.report_at(100, true);
    assert!(rich.contains("[####------------] 25.0%"));
    assert!(rich.contains("[################] 101.2%"));
    assert_eq!(account.report_at(3_700, true), "");
}

#[test]
fn uncapped_gateway_spend_uses_utc_periods_without_inventing_a_limit() {
    let account = AccountUsage {
        limits: RateLimits::default(),
        gateway: GatewayUsageStatus::Current(GatewayUsage::Uncapped {
            today_usd: 13.06,
            week_usd: 80.76,
            month_usd: 272.06,
        }),
    };
    assert_eq!(
        prepend_account_usage("Session usage".into(), &account.report_at(100, false)),
        "Estimated spend (UTC)\n$13.06 today · $80.76 this week · $272.06 this month\n\nSession usage"
    );
}

#[test]
fn search_fees_are_added_after_model_token_premiums_and_managed_token_rates() {
    let base = RecordedUsage {
        model: Some("claude-opus-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            fast: true,
            inference_geo: Some(InferenceGeo::Us),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    for (product, pricing) in [
        (WebSearchPricing::ClaudeApi, Pricing::default()),
        (
            WebSearchPricing::VertexAi,
            Pricing::from_managed(&json!({"multiplier":0.5})),
        ),
    ] {
        let mut with_searches = base.clone();
        with_searches.tokens.web_search_requests = Some(3);
        with_searches.tokens.web_search_pricing = Some(product);
        let token_charge = pricing
            .price("anthropic", &base, counts(&base.tokens))
            .unwrap();
        let total = pricing
            .price("anthropic", &with_searches, counts(&base.tokens))
            .unwrap();
        assert_eq!(total.nanodollars, token_charge.nanodollars + 30_000_000);
        assert_eq!(total.basis, token_charge.basis);
    }
}

#[test]
fn known_search_fees_count_toward_budget_even_when_token_cost_is_unknown() {
    let reply = RecordedUsage {
        model: Some("unpriced-deployment".into()),
        tokens: TokenUsage {
            web_search_requests: Some(2),
            web_search_pricing: Some(WebSearchPricing::ClaudeApi),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    let spend = Spend::with_limit(Some(0.015));
    assert!(spend.record(&reply));
    let (amount, models) = spend.result();
    assert_eq!(amount, 0.02);
    assert_eq!(models["unpriced-deployment"]["costUSD"], 0.02);
    assert_eq!(models["unpriced-deployment"]["costBasis"], "unknown");
    let report = Pricing::default().report("anthropic", &[reply]);
    assert!(
        report.starts_with("Estimated cost:        $0.0200 (partial"),
        "{report}"
    );
}

#[test]
fn estimates_keep_known_token_charges_and_mark_gateway_or_legacy_search_fees_unknown() {
    let gateway = RecordedUsage {
        model: Some("claude-opus-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            web_search_requests: Some(3),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    let mut direct = gateway.clone();
    direct.tokens.web_search_pricing = Some(WebSearchPricing::ClaudeApi);
    let spend = Spend::default();
    spend.restore(&[gateway, direct]);
    let (amount, models) = spend.result();
    assert_eq!(amount, 0.0316);
    assert_eq!(models["claude-opus-5-5"]["webSearchRequests"], 6);
    assert_eq!(models["claude-opus-5-5"]["costBasis"], "unknown");
}

#[test]
fn managed_rows_use_exact_then_builtin_rates_for_all_cache_writes() {
    let pricing = Pricing::from_managed(&json!({
        "multiplier": 0.5,
        "overrides": {
            "claude-opus-5-5": {"input": 0.5, "output": 2, "cacheRead": 0.1, "cacheWrite": 1.5},
            "global.anthropic.claude-opus-5-5": {"input": 1, "output": 4, "cacheRead": 0.2, "cacheWrite": 3}
        }
    }));
    let tokens = TokenUsage {
        input_tokens: Some(4000),
        output_tokens: Some(1000),
        cache_read_input_tokens: Some(1000),
        cache_write_input_tokens: Some(2000),
        fast: true,
        one_hour_cache_write_input_tokens: Some(1000),
        inference_geo: Some(InferenceGeo::Us),
        ..TokenUsage::default()
    };
    for (model, expected) in [
        ("claude-opus-5-5-20261101", 2_800_000),
        ("anthropic.claude-opus-5-5", 2_800_000),
        ("global.anthropic.claude-opus-5-5", 5_600_000),
    ] {
        let charge = pricing
            .price(
                "anthropic",
                &RecordedUsage {
                    model: Some(model.to_owned()),
                    tokens: tokens.clone(),
                    ..Default::default()
                },
                counts(&tokens),
            )
            .unwrap();
        assert_eq!(
            (charge.nanodollars, charge.basis),
            (expected, "managed"),
            "{model}"
        );
    }
}

#[test]
fn managed_rate_validation_preserves_valid_rows_and_list_fallback() {
    let pricing = Pricing::from_managed(&json!({
        "multiplier": 11,
        "overrides": {
            "claude-sonnet-5-5": {"input": 10001, "output": 0, "cacheRead": 0, "cacheWrite": 0},
            "gateway-sonnet": {"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0}
        }
    }));
    let tokens = TokenUsage {
        input_tokens: Some(2000),
        output_tokens: Some(100),
        ..Default::default()
    };
    for (model, expected, basis) in [
        ("claude-sonnet-5-5", 5_000_000, "list"),
        ("gateway-sonnet", 0, "managed"),
    ] {
        let charge = pricing
            .price(
                "anthropic",
                &RecordedUsage {
                    model: Some(model.to_owned()),
                    tokens: tokens.clone(),
                    ..Default::default()
                },
                counts(&tokens),
            )
            .unwrap();
        assert_eq!((charge.nanodollars, charge.basis), (expected, basis));
    }
    let unpriced = RecordedUsage {
        model: Some("gateway-sonnet-20260102".into()),
        tokens: tokens.clone(),
        ..Default::default()
    };
    assert!(
        pricing
            .price("anthropic", &unpriced, counts(&tokens))
            .is_none()
    );

    let multiplier = Pricing::from_managed(&json!({"multiplier": 2}));
    let reply = RecordedUsage {
        model: Some("claude-sonnet-5-5".into()),
        tokens,
        ..Default::default()
    };
    let charge = multiplier
        .price("anthropic", &reply, counts(&reply.tokens))
        .unwrap();
    assert_eq!((charge.nanodollars, charge.basis), (10_000_000, "managed"));
}

#[test]
fn restored_cost_is_reported_and_only_new_cost_counts_against_the_budget() {
    let spend = Spend::with_limit(Some(0.006));
    let reply = RecordedUsage {
        model: Some("claude-sonnet-4-6".into()),
        tokens: TokenUsage {
            input_tokens: Some(1000),
            output_tokens: Some(0),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    spend.restore(std::slice::from_ref(&reply));
    assert!(!spend.exhausted());
    assert!(!spend.record(&reply));
    assert!(spend.record(&reply));
    assert!(spend.exhausted());
    let (total, models) = spend.result();
    assert_eq!(total, 0.009);
    assert_eq!(models["claude-sonnet-4-6"]["inputTokens"], 3000);
    assert_eq!(models["claude-sonnet-4-6"]["costUSD"], total);
    spend.reset();
    assert_eq!(spend.result(), (0.0, json!({})));
    assert!(!spend.record(&reply));
    assert!(spend.record(&reply));
}

#[test]
fn budget_requires_a_finite_positive_amount() {
    for invalid in ["", "0", "-1", "NaN", "inf", "1 dollar"] {
        assert!(parse_budget(invalid).is_err(), "{invalid}");
    }
    assert_eq!(parse_budget("1e-8"), Ok(1.0e-8));
}

#[test]
fn prices_haiku_per_reply_using_the_total_prompt_length() {
    let usage = |cache_read, output| RecordedUsage {
        model: Some("claude-haiku-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(1000 + cache_read),
            cache_read_input_tokens: Some(cache_read),
            output_tokens: Some(output),
            ..TokenUsage::default()
        },
        api_duration_ms: Some(100),
        activity: None,
        effort: None,
    };
    let report = Pricing::default().report("anthropic", &[usage(99_000, 200), usage(99_001, 300)]);
    assert!(
        report.starts_with("Estimated cost:        $0.0074"),
        "{report}"
    );
    assert!(report.contains("200ms"));
    assert!(report.contains("2000 input, 500 output, 198001 cache read, 0 cache write"));
}

#[test]
fn charges_the_response_speed_and_the_reported_cache_lifetimes() {
    let mut reply = RecordedUsage {
        model: Some("claude-opus-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(4000),
            output_tokens: Some(1000),
            cache_read_input_tokens: Some(1000),
            cache_write_input_tokens: Some(2000),
            fast: true,
            one_hour_cache_write_input_tokens: Some(1000),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    let counts = counts(&reply.tokens);
    let pricing = Pricing::default();
    assert_eq!(
        pricing
            .price("anthropic", &reply, counts)
            .unwrap()
            .nanodollars,
        74_400_000
    );
    reply.tokens.fast = false;
    assert_eq!(
        pricing
            .price("anthropic", &reply, counts)
            .unwrap()
            .nanodollars,
        37_200_000
    );
}

#[test]
fn prices_inference_geography_per_reply_and_preserves_legacy_rates() {
    let pricing = Pricing::default();
    let mut reply = RecordedUsage {
        model: Some("claude-opus-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(4000),
            output_tokens: Some(1000),
            cache_read_input_tokens: Some(1000),
            cache_write_input_tokens: Some(2000),
            fast: true,
            one_hour_cache_write_input_tokens: Some(1000),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    let tokens = counts(&reply.tokens);
    let mut replies = Vec::new();
    for (geo, expected) in [
        (None, 74_400_000),
        (Some(InferenceGeo::Global), 74_400_000),
        (Some(InferenceGeo::Us), 81_840_000),
    ] {
        reply.tokens.inference_geo = geo;
        let charge = pricing.price("anthropic", &reply, tokens).unwrap();
        assert_eq!(charge.nanodollars, expected);
        replies.push(reply.clone());
    }
    let spend = Spend::with_limit(Some(0.08));
    spend.restore(&replies[..2]);
    assert!(!spend.exhausted());
    assert!(spend.record(&replies[2]));
    assert!(spend.exhausted());
    assert_eq!(spend.result().0, 0.23064);
    assert!(
        pricing
            .report("anthropic", &replies)
            .starts_with("Estimated cost:        $0.2306")
    );

    reply.model = Some("claude-opus-4-5-20251101".into());
    reply.tokens.fast = false;
    assert_eq!(
        pricing
            .price("anthropic", &reply, tokens)
            .unwrap()
            .nanodollars,
        46_750_000
    );
}

#[test]
fn reports_legacy_token_usage_without_assigning_a_current_price() {
    let reply = RecordedUsage {
        tokens: TokenUsage {
            input_tokens: Some(17),
            ..TokenUsage::default()
        },
        ..RecordedUsage::default()
    };
    let report = Pricing::default().report("anthropic", &[reply]);
    assert!(report.starts_with("Estimated cost:        unavailable"));
    assert!(report.contains("Unknown model: 17 input"));
}
