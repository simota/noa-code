use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use reqwest::{Client, StatusCode, Url};
use serde_json::Value;

const SPEND_REFRESH: Duration = Duration::from_secs(300);
const SPEND_TIMEOUT: Duration = Duration::from_secs(5);
const ACCOUNT_USAGE_MAX_AGE: Duration = Duration::from_secs(60 * 60);
const MAX_SPEND_RESPONSE: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateLimitWindow {
    pub used_percentage: f64,
    pub resets_at: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RateLimits {
    pub five_hour: Option<RateLimitWindow>,
    pub seven_day: Option<RateLimitWindow>,
    pub spend_limit: Option<RateLimitWindow>,
    pub spend_details: Option<SpendLimitDetails>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpendLimitDetails {
    pub used_usd: f64,
    pub limit_usd: f64,
    pub period: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GatewayUsage {
    Capped(RateLimitWindow, Option<SpendLimitDetails>),
    Uncapped {
        today_usd: f64,
        week_usd: f64,
        month_usd: f64,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum GatewayUsageStatus {
    #[default]
    Unsupported,
    Current(GatewayUsage),
    Unavailable {
        rate_limited: bool,
        last_known: Option<(GatewayUsage, Duration)>,
    },
}

#[derive(PartialEq, Eq)]
enum UsageRequestError {
    Unsupported,
    RateLimited,
    Unavailable,
}

fn parse_gateway_usage(value: &Value) -> Option<GatewayUsage> {
    let usage = &value["extra_usage"];
    if usage
        .get("currency")
        .is_some_and(|currency| currency != "USD")
    {
        return None;
    }
    if value["limits"].as_array()?.is_empty() && usage.get("monthly_limit")?.is_null() {
        return Some(GatewayUsage::Uncapped {
            today_usd: usd_from_cents(&usage["daily"]["used_credits"])?,
            week_usd: usd_from_cents(&usage["weekly"]["used_credits"])?,
            month_usd: usd_from_cents(&usage["used_credits"])?,
        });
    }
    let active = active_spend(value)?;
    let used_percentage = active["percent"].as_f64()?;
    let resets_at = utc_seconds(active["resets_at"].as_str()?)?;
    if !used_percentage.is_finite() || used_percentage < 0.0 {
        return None;
    }
    Some(GatewayUsage::Capped(
        RateLimitWindow {
            used_percentage,
            resets_at,
        },
        parse_spend_details(value, resets_at),
    ))
}

fn active_spend(value: &Value) -> Option<&Value> {
    value["limits"]
        .as_array()?
        .iter()
        .find(|limit| limit["kind"] == "spend" && limit["is_active"] == true)
}

fn usd_from_cents(value: &Value) -> Option<f64> {
    let amount = value.as_f64()?;
    (amount.is_finite() && amount >= 0.0).then_some(amount / 100.0)
}

fn parse_spend_details(value: &Value, reset: u64) -> Option<SpendLimitDetails> {
    let usage = &value["extra_usage"];
    if usage["is_enabled"] != true || usage["currency"] != "USD" {
        return None;
    }
    let active = active_spend(value)?;
    let period = match active["group"].as_str()? {
        "daily" => "daily",
        "weekly" => "weekly",
        "monthly" => "monthly",
        _ => return None,
    };
    if utc_seconds(active["resets_at"].as_str()?)? != reset {
        return None;
    }
    Some(SpendLimitDetails {
        used_usd: usd_from_cents(&usage["used_credits"])?,
        limit_usd: usd_from_cents(&usage["monthly_limit"])?,
        period,
    })
}

fn utc_seconds(timestamp: &str) -> Option<u64> {
    let (date, time) = timestamp.split_once('T')?;
    let time = time
        .strip_suffix('Z')
        .or_else(|| time.strip_suffix("+00:00"))?;
    let (time, fraction) = time
        .split_once('.')
        .map_or((time, None), |(time, rest)| (time, Some(rest)));
    if fraction
        .is_some_and(|digits| digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let [year, month, day] = date.split('-').collect::<Vec<_>>().try_into().ok()?;
    let [hour, minute, second] = time.split(':').collect::<Vec<_>>().try_into().ok()?;
    let number = |text: &str, len| {
        (text.len() == len && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<u64>().ok())
            .flatten()
    };
    let year = number(year, 4)?;
    let month = number(month, 2)?;
    let day = number(day, 2)?;
    let hour = number(hour, 2)?;
    let minute = number(minute, 2)?;
    let second = number(second, 2)?;
    if year < 1970 || !(1..=12).contains(&month) || hour >= 24 || minute >= 60 || second >= 60 {
        return None;
    }
    let leap_days = |year| year / 4 - year / 100 + year / 400;
    let leap = leap_days(year) - leap_days(year - 1);
    let month_offsets = [
        0,
        31,
        59 + leap,
        90 + leap,
        120 + leap,
        151 + leap,
        181 + leap,
        212 + leap,
        243 + leap,
        273 + leap,
        304 + leap,
        334 + leap,
        365 + leap,
    ];
    let preceding = month_offsets[(month - 1) as usize];
    let month_length = month_offsets[month as usize] - preceding;
    if !(1..=month_length).contains(&day) {
        return None;
    }
    let days = (year - 1970) * 365 + leap_days(year - 1) - leap_days(1969) + preceding + day - 1;
    Some(days * 86400 + hour * 3600 + minute * 60 + second)
}

#[derive(PartialEq, Eq)]
pub(super) struct SpendEndpoint {
    url: Url,
    authorization: HeaderValue,
}

impl SpendEndpoint {
    pub(super) fn new(base: &str, headers: &HeaderMap) -> Option<Self> {
        let mut url = Url::parse(base).ok()?;
        let host = url.host_str()?.trim_end_matches('.');
        let loopback = host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|addr| addr.is_loopback());
        let safe_transport = url.scheme() == "https" || url.scheme() == "http" && loopback;
        if !safe_transport
            || host == "api.anthropic.com"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let mut authorization = headers.get(AUTHORIZATION)?.clone();
        let (scheme, token) = authorization.to_str().ok()?.split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") || token.trim().is_empty() {
            return None;
        }
        authorization.set_sensitive(true);
        url.path_segments_mut()
            .ok()?
            .pop_if_empty()
            .extend(["api", "oauth", "usage"]);
        Some(Self { url, authorization })
    }

    pub(super) fn matches_origin(&self, url: &Url) -> bool {
        super::headers::same_origin(&self.url, url)
    }

    async fn fetch(&self) -> Result<Value, UsageRequestError> {
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| UsageRequestError::Unavailable)?;
        tokio::time::timeout(SPEND_TIMEOUT, async {
            let mut response = http
                .get(self.url.clone())
                .header(AUTHORIZATION, self.authorization.clone())
                .send()
                .await
                .map_err(|_| UsageRequestError::Unavailable)?;
            match response.status() {
                StatusCode::TOO_MANY_REQUESTS => return Err(UsageRequestError::RateLimited),
                StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::NOT_IMPLEMENTED => {
                    return Err(UsageRequestError::Unsupported);
                }
                status if status.is_success() => {}
                _ => return Err(UsageRequestError::Unavailable),
            }
            let mut body = Vec::new();
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| UsageRequestError::Unavailable)?
            {
                if body.len() + chunk.len() > MAX_SPEND_RESPONSE {
                    return Err(UsageRequestError::Unavailable);
                }
                body.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&body).map_err(|_| UsageRequestError::Unavailable)
        })
        .await
        .map_err(|_| UsageRequestError::Unavailable)?
    }

    pub(super) async fn account_usage(
        self,
        tracker: Option<&RateLimitTracker>,
    ) -> GatewayUsageStatus {
        let account = self
            .fetch()
            .await
            .and_then(|value| parse_gateway_usage(&value).ok_or(UsageRequestError::Unavailable));
        self.account_status(account, tracker, Instant::now())
    }

    fn account_status(
        self,
        result: Result<GatewayUsage, UsageRequestError>,
        tracker: Option<&RateLimitTracker>,
        now: Instant,
    ) -> GatewayUsageStatus {
        match result {
            Ok(usage) => {
                if let Some(tracker) = tracker {
                    tracker.0.lock().expect("rate limits").account = Some(AccountSnapshot {
                        endpoint: self,
                        usage,
                        stored: now,
                    });
                }
                GatewayUsageStatus::Current(usage)
            }
            Err(UsageRequestError::Unsupported) => GatewayUsageStatus::Unsupported,
            Err(error) => GatewayUsageStatus::Unavailable {
                rate_limited: error == UsageRequestError::RateLimited,
                last_known: tracker.and_then(|tracker| {
                    let state = tracker.0.lock().expect("rate limits");
                    let snapshot = state.account.as_ref()?;
                    let age = now.saturating_duration_since(snapshot.stored);
                    (snapshot.endpoint == self && age < ACCOUNT_USAGE_MAX_AGE)
                        .then_some((snapshot.usage, age))
                }),
            },
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct SpendQuery {
    endpoint: SpendEndpoint,
    reset: u64,
}

impl SpendQuery {
    async fn fetch(&self) -> Option<SpendLimitDetails> {
        parse_spend_details(&self.endpoint.fetch().await.ok()?, self.reset)
    }
}

struct SpendPoll {
    query: Arc<SpendQuery>,
    next_refresh: Instant,
}

struct AccountSnapshot {
    endpoint: SpendEndpoint,
    usage: GatewayUsage,
    stored: Instant,
}

#[derive(Default)]
struct State {
    generation: u64,
    limits: RateLimits,
    spend: Option<SpendPoll>,
    account: Option<AccountSnapshot>,
}

#[derive(Clone, Default)]
pub struct RateLimitTracker(Arc<Mutex<State>>);

impl RateLimitTracker {
    pub fn snapshot(&self) -> RateLimits {
        self.0.lock().expect("rate limits").limits
    }

    pub fn reset(&self) {
        let mut current = self.0.lock().expect("rate limits");
        *current = State {
            generation: current.generation + 1,
            account: current.account.take(),
            ..State::default()
        };
    }

    pub(super) fn generation(&self) -> u64 {
        self.0.lock().expect("rate limits").generation
    }

    pub(super) fn observe(
        &self,
        generation: u64,
        headers: &HeaderMap,
        success: bool,
        gateway: bool,
        spend_endpoint: Option<SpendEndpoint>,
        now: Instant,
    ) -> Option<Arc<SpendQuery>> {
        let mut reported = parse(headers, gateway);
        let mut current = self.0.lock().expect("rate limits");
        if generation != current.generation || !success && reported == RateLimits::default() {
            return None;
        }
        let query = spend_endpoint
            .zip(reported.spend_limit)
            .filter(|_| {
                headers
                    .get("anthropic-ratelimit-unified-overage-scope")
                    .is_none_or(|scope| scope != "group_pool")
            })
            .map(|(endpoint, window)| SpendQuery {
                endpoint,
                reset: window.resets_at,
            });
        if current
            .spend
            .as_ref()
            .is_some_and(|spend| Some(spend.query.as_ref()) == query.as_ref())
        {
            reported.spend_details = current.limits.spend_details;
        } else {
            current.spend = query.map(|query| SpendPoll {
                query: Arc::new(query),
                next_refresh: now,
            });
        }
        current.limits = reported;
        let spend = current
            .spend
            .as_mut()
            .filter(|spend| spend.next_refresh <= now)?;
        spend.next_refresh = now + SPEND_REFRESH;
        Some(spend.query.clone())
    }

    pub(super) fn fetch_spend(&self, query: Arc<SpendQuery>) {
        let tracker = self.clone();
        tokio::spawn(async move {
            let details = query.fetch().await;
            tracker.finish_spend(&query, details);
        });
    }

    fn finish_spend(&self, query: &Arc<SpendQuery>, details: Option<SpendLimitDetails>) {
        let mut current = self.0.lock().expect("rate limits");
        if current
            .spend
            .as_ref()
            .is_some_and(|pending| Arc::ptr_eq(query, &pending.query))
        {
            current.limits.spend_details = details;
        }
    }
}

fn parse(headers: &HeaderMap, gateway: bool) -> RateLimits {
    let read = |name| headers.get(name)?.to_str().ok();
    let window = |utilization, reset, cap: bool| {
        let fraction = read(utilization)?.parse::<f64>().ok()?;
        let resets_at = read(reset)?.parse::<u64>().ok()?;
        let percent = fraction * 100.0;
        (percent.is_finite() && percent >= 0.0 && resets_at > 0).then_some(RateLimitWindow {
            used_percentage: if cap { percent.min(100.0) } else { percent },
            resets_at,
        })
    };
    let spend = gateway
        && (read("anthropic-ratelimit-unified-representative-claim") == Some("overage")
            || read("anthropic-ratelimit-unified-overage-disabled-reason")
                == Some("org_spend_cap_reached"));
    RateLimits {
        five_hour: window(
            "anthropic-ratelimit-unified-5h-utilization",
            "anthropic-ratelimit-unified-5h-reset",
            true,
        ),
        seven_day: window(
            "anthropic-ratelimit-unified-7d-utilization",
            "anthropic-ratelimit-unified-7d-reset",
            true,
        ),
        spend_limit: spend
            .then(|| {
                window(
                    "anthropic-ratelimit-unified-overage-utilization",
                    "anthropic-ratelimit-unified-overage-reset",
                    false,
                )
            })
            .flatten(),
        spend_details: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn account_usage_only_falls_back_to_a_recent_snapshot_for_the_same_account() {
        let endpoint = |base, token| {
            let mut headers = HeaderMap::new();
            headers.insert(AUTHORIZATION, HeaderValue::from_static(token));
            SpendEndpoint::new(base, &headers).unwrap()
        };
        let base = "https://gateway.example";
        let token = "Bearer account-fixture";
        let tracker = RateLimitTracker::default();
        let start = Instant::now();
        let usage = GatewayUsage::Uncapped {
            today_usd: 1.0,
            week_usd: 8.0,
            month_usd: 27.0,
        };
        assert_eq!(
            endpoint(base, token).account_status(Ok(usage), Some(&tracker), start),
            GatewayUsageStatus::Current(usage),
        );
        tracker.reset();
        let recent = Duration::from_secs(59 * 60);
        let failed = |base, token, age| {
            endpoint(base, token).account_status(
                Err(UsageRequestError::RateLimited),
                Some(&tracker),
                start + age,
            )
        };
        assert_eq!(
            failed(base, token, recent),
            GatewayUsageStatus::Unavailable {
                rate_limited: true,
                last_known: Some((usage, recent)),
            },
        );
        for result in [
            failed(base, token, ACCOUNT_USAGE_MAX_AGE),
            failed(base, "Bearer other-account", recent),
            failed("https://other.example", token, recent),
        ] {
            assert_eq!(
                result,
                GatewayUsageStatus::Unavailable {
                    rate_limited: true,
                    last_known: None,
                },
            );
        }
        assert_eq!(
            endpoint(base, token).account_status(
                Err(UsageRequestError::Unsupported),
                Some(&tracker),
                start + recent,
            ),
            GatewayUsageStatus::Unsupported,
        );
        let updated = GatewayUsage::Uncapped {
            today_usd: 2.0,
            week_usd: 9.0,
            month_usd: 28.0,
        };
        endpoint(base, token).account_status(Ok(updated), Some(&tracker), start + recent);
        let age = Duration::from_secs(120);
        assert_eq!(
            failed(base, token, recent + age),
            GatewayUsageStatus::Unavailable {
                rate_limited: true,
                last_known: Some((updated, age)),
            },
        );
    }

    #[test]
    fn parses_uncapped_gateway_totals_and_rejects_missing_periods() {
        let mut response = json!({
            "limits": [],
            "extra_usage": {
                "currency": "USD", "monthly_limit": null, "used_credits": 27206,
                "daily": {"limit": null, "used_credits": 1306},
                "weekly": {"limit": null, "used_credits": 8076}
            }
        });
        assert_eq!(
            parse_gateway_usage(&response),
            Some(GatewayUsage::Uncapped {
                today_usd: 13.06,
                week_usd: 80.76,
                month_usd: 272.06,
            })
        );
        response["extra_usage"]["weekly"]["used_credits"] = Value::Null;
        assert_eq!(parse_gateway_usage(&response), None);
    }

    fn headers(entries: &[(&'static str, &'static str)]) -> HeaderMap {
        entries
            .iter()
            .map(|(name, value)| {
                (
                    reqwest::header::HeaderName::from_static(name),
                    reqwest::header::HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn windows_use_fractional_usage_and_independent_reset_times() {
        let response = headers(&[
            ("anthropic-ratelimit-unified-5h-utilization", "0.2375"),
            ("anthropic-ratelimit-unified-5h-reset", "1772413200"),
            ("anthropic-ratelimit-unified-7d-utilization", "1.05"),
            ("anthropic-ratelimit-unified-7d-reset", "1773018000"),
            ("anthropic-ratelimit-unified-reset", "1772413201"),
            ("anthropic-ratelimit-unified-overage-utilization", "0.99"),
        ]);
        assert_eq!(
            parse(&response, false),
            RateLimits {
                five_hour: Some(RateLimitWindow {
                    used_percentage: 23.75,
                    resets_at: 1772413200,
                }),
                seven_day: Some(RateLimitWindow {
                    used_percentage: 100.0,
                    resets_at: 1773018000,
                }),
                spend_limit: None,
                spend_details: None,
            }
        );
    }

    fn spend_payload() -> Value {
        json!({
            "limits": [
                {"kind":"spend","group":"weekly","resets_at":"2026-09-28T00:00:00Z","is_active":false},
                {"kind":"spend","group":"monthly","resets_at":"2026-10-01T00:00:00.000Z","is_active":true}
            ],
            "extra_usage": {"is_enabled":true,"currency":"USD","used_credits":27140,"monthly_limit":50000}
        })
    }

    #[test]
    fn spend_amounts_match_the_active_reset_and_convert_cents_to_usd() {
        let mut payload = spend_payload();
        payload["limits"][1]["percent"] = json!(54.0);
        assert_eq!(
            parse_spend_details(&payload, 1790812800),
            Some(SpendLimitDetails {
                used_usd: 271.4,
                limit_usd: 500.0,
                period: "monthly"
            })
        );
        assert_eq!(parse_spend_details(&payload, 1790812801), None);
        assert_eq!(parse_spend_details(&payload, 1790553600), None);
        assert_eq!(
            parse_gateway_usage(&payload),
            Some(GatewayUsage::Capped(
                RateLimitWindow {
                    used_percentage: 54.0,
                    resets_at: 1790812800
                },
                parse_spend_details(&payload, 1790812800),
            ))
        );
    }

    #[test]
    fn disabled_or_non_usd_spend_details_are_ignored() {
        let mut payload = spend_payload();
        payload["extra_usage"]["currency"] = json!("JPY");
        assert_eq!(parse_spend_details(&payload, 1790812800), None);
        payload["extra_usage"]["currency"] = json!("USD");
        payload["extra_usage"]["is_enabled"] = json!(false);
        assert_eq!(parse_spend_details(&payload, 1790812800), None);
    }

    #[test]
    fn gateway_reset_timestamps_accept_utc_and_validate_the_calendar_date() {
        assert_eq!(
            utc_seconds("2024-02-29T12:01:02.123+00:00"),
            Some(1709208062)
        );
        assert_eq!(utc_seconds("2026-02-29T00:00:00Z"), None);
        assert_eq!(utc_seconds("2026-10-01T00:00:00+05:00"), None);
        assert_eq!(utc_seconds("2026-10-01T00:00:00.Z"), None);
    }

    #[test]
    fn gateway_only_uses_the_configured_origin_and_preserves_the_proxy_prefix() {
        let client = Client::new();
        let base = "https://gateway.example.test/my/proxy/";
        let request = client
            .post("https://gateway.example.test/my/proxy/v1/messages")
            .bearer_auth("fixture-bearer")
            .build()
            .unwrap();
        let target = SpendEndpoint::new(base, request.headers()).unwrap();
        assert_eq!(
            target.url.as_str(),
            "https://gateway.example.test/my/proxy/api/oauth/usage"
        );
        assert!(target.authorization.is_sensitive());
        let redirected = Url::parse("https://other.example.test/").unwrap();
        assert!(!target.matches_origin(&redirected));
        assert!(
            !SpendEndpoint::new(redirected.as_str(), request.headers())
                .unwrap()
                .matches_origin(request.url())
        );
        let no_bearer = client
            .post(request.url().clone())
            .header("x-api-key", "fixture")
            .build()
            .unwrap();
        assert!(SpendEndpoint::new(base, no_bearer.headers()).is_none());
        let direct = client
            .post("https://api.anthropic.com/v1/messages")
            .bearer_auth("fixture")
            .build()
            .unwrap();
        assert!(SpendEndpoint::new("https://api.anthropic.com", direct.headers()).is_none());
    }

    #[test]
    fn spend_refresh_respects_the_interval_and_ignores_results_for_replaced_caps() {
        let tracker = RateLimitTracker::default();
        let gateway = headers(&[
            ("anthropic-ratelimit-unified-overage-utilization", "0.54"),
            ("anthropic-ratelimit-unified-overage-reset", "1790812800"),
            (
                "anthropic-ratelimit-unified-representative-claim",
                "overage",
            ),
        ]);
        let now = Instant::now();
        let request = |auth: &'static str, at, response: &HeaderMap| {
            let endpoint = SpendEndpoint {
                url: Url::parse("https://gateway.example.test/api/oauth/usage").unwrap(),
                authorization: HeaderValue::from_static(auth),
            };
            tracker.observe(
                tracker.generation(),
                response,
                true,
                true,
                Some(endpoint),
                at,
            )
        };
        let first = request("Bearer fixture-one", now, &gateway).unwrap();
        assert!(
            request(
                "Bearer fixture-one",
                now + Duration::from_secs(299),
                &gateway
            )
            .is_none()
        );
        let detail = parse_spend_details(&spend_payload(), 1790812800);
        tracker.finish_spend(&first, detail);
        let repeat = request("Bearer fixture-one", now + SPEND_REFRESH, &gateway).unwrap();
        assert_eq!(tracker.snapshot().spend_details, detail);
        tracker.finish_spend(&repeat, None);
        assert_eq!(tracker.snapshot().spend_details, None);
        let second = request("Bearer fixture-two", now + SPEND_REFRESH, &gateway).unwrap();
        tracker.finish_spend(&first, detail);
        assert_eq!(tracker.snapshot().spend_details, None);
        tracker.finish_spend(&second, detail);
        assert_eq!(tracker.snapshot().spend_details, detail);
        let mut group = gateway.clone();
        group.insert(
            "anthropic-ratelimit-unified-overage-scope",
            HeaderValue::from_static("group_pool"),
        );
        assert!(request("Bearer fixture-two", now + SPEND_REFRESH, &group).is_none());
        tracker.finish_spend(&second, detail);
        assert_eq!(tracker.snapshot().spend_details, None);
        assert!(tracker.snapshot().spend_limit.is_some());
    }

    #[test]
    fn rejects_incomplete_or_invalid_windows_and_accepts_gateway_overage() {
        let response = headers(&[
            ("anthropic-ratelimit-unified-5h-utilization", "NaN"),
            ("anthropic-ratelimit-unified-5h-reset", "1772413200"),
            ("anthropic-ratelimit-unified-7d-utilization", "0.41"),
            ("anthropic-ratelimit-unified-overage-utilization", "1.25"),
            ("anthropic-ratelimit-unified-overage-reset", "1773018000"),
            (
                "anthropic-ratelimit-unified-representative-claim",
                "overage",
            ),
        ]);
        assert_eq!(parse(&response, false), RateLimits::default());
        assert_eq!(
            parse(&response, true),
            RateLimits {
                spend_limit: Some(RateLimitWindow {
                    used_percentage: 125.0,
                    resets_at: 1773018000,
                }),
                ..RateLimits::default()
            }
        );
    }

    #[test]
    fn clearing_ignores_old_responses_and_a_success_without_limits_clears_the_snapshot() {
        let tracker = RateLimitTracker::default();
        let gateway = headers(&[
            ("anthropic-ratelimit-unified-overage-utilization", "1"),
            ("anthropic-ratelimit-unified-overage-reset", "1773018000"),
            (
                "anthropic-ratelimit-unified-overage-disabled-reason",
                "org_spend_cap_reached",
            ),
        ]);
        let old = tracker.generation();
        let now = Instant::now();
        tracker.observe(old, &gateway, false, true, None, now);
        assert_eq!(
            tracker.snapshot().spend_limit.unwrap().used_percentage,
            100.0
        );
        tracker.observe(old, &HeaderMap::new(), false, true, None, now);
        assert!(tracker.snapshot().spend_limit.is_some());
        tracker.reset();
        tracker.observe(old, &gateway, false, true, None, now);
        assert_eq!(tracker.snapshot(), RateLimits::default());
        let new = tracker.generation();
        tracker.observe(new, &gateway, false, true, None, now);
        assert!(tracker.snapshot().spend_limit.is_some());
        tracker.observe(new, &HeaderMap::new(), true, true, None, now);
        assert_eq!(tracker.snapshot(), RateLimits::default());
    }
}
