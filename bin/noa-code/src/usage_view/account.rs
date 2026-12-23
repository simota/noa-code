use std::fmt::Write as _;
use std::time::{Duration, UNIX_EPOCH};

use noa_code_anthropic::{
    GatewayUsage, GatewayUsageStatus, RateLimitTracker, RateLimitWindow, RateLimits,
    SpendLimitDetails,
};

#[derive(Default)]
pub(crate) struct AccountUsage {
    pub(super) limits: RateLimits,
    pub(super) gateway: GatewayUsageStatus,
}

impl AccountUsage {
    pub(crate) fn cached(tracker: Option<&RateLimitTracker>) -> Self {
        Self {
            limits: tracker.map_or_else(RateLimits::default, RateLimitTracker::snapshot),
            gateway: GatewayUsageStatus::Unsupported,
        }
    }

    pub(crate) async fn load(command: &str, api: Option<&crate::providers::Api>) -> Self {
        let Some(api) = api.filter(|_| command == "usage") else {
            return Self::default();
        };
        let cached = Self::cached(api.rate_limits.as_ref());
        let time = UNIX_EPOCH.elapsed().ok().map(|elapsed| elapsed.as_secs());
        if let Some(window) = cached.limits.spend_limit
            && time.is_some_and(|now| window.resets_at > now)
        {
            return cached;
        }
        Self::fetch(api).await
    }

    pub(super) async fn fetch(api: &crate::providers::Api) -> Self {
        let gateway = api.clone().anthropic_client().gateway_usage_status().await;
        Self {
            gateway,
            ..Self::cached(api.rate_limits.as_ref())
        }
    }

    pub(crate) async fn refreshed_report(
        api: &crate::providers::Api,
        previous: &str,
        bars: bool,
    ) -> String {
        let report = Self::load("usage", Some(api)).await.report(bars);
        if report == previous {
            String::new()
        } else {
            report
        }
    }

    pub(crate) fn report(&self, bars: bool) -> String {
        UNIX_EPOCH.elapsed().map_or_else(
            |_| String::new(),
            |elapsed| self.report_at(elapsed.as_secs(), bars),
        )
    }

    pub(super) fn report_at(&self, now: u64, bars: bool) -> String {
        let active = |window: &RateLimitWindow| window.resets_at > now;
        let (gateway, failure) = match self.gateway {
            GatewayUsageStatus::Unsupported => (None, None),
            GatewayUsageStatus::Current(usage) => (Some(usage), None),
            GatewayUsageStatus::Unavailable {
                rate_limited,
                last_known,
            } => (
                last_known.map(|(usage, _)| usage),
                Some((rate_limited, last_known.map(|(_, age)| age))),
            ),
        };
        let header_spend = self.limits.spend_limit.filter(active);
        let gateway = gateway.filter(|usage| {
            header_spend.is_none()
                && !matches!(usage, GatewayUsage::Capped(window, _) if !active(window))
        });
        let spend = header_spend
            .map(|window| (window, self.limits.spend_details))
            .or(match gateway {
                Some(GatewayUsage::Capped(window, details)) => Some((window, details)),
                _ => None,
            });
        let mut report = self.window_report(now, bars, spend.map(|(window, _)| window));
        if let Some((_, Some(details))) = spend {
            append_spend_details(&mut report, details);
        }
        if spend.is_none()
            && let Some(GatewayUsage::Uncapped {
                today_usd,
                week_usd,
                month_usd,
            }) = gateway
        {
            append_uncapped_spend(&mut report, today_usd, week_usd, month_usd);
        }
        if let Some((rate_limited, last_known)) = failure {
            append_failure(
                &mut report,
                rate_limited,
                last_known.filter(|_| gateway.is_some()),
            );
        }
        report
    }

    fn window_report(&self, now: u64, bars: bool, spend: Option<RateLimitWindow>) -> String {
        let active = |window: &RateLimitWindow| window.resets_at > now;
        let mut report = String::new();
        for (title, window) in [
            ("5-hour", self.limits.five_hour.filter(active)),
            ("7-day", self.limits.seven_day.filter(active)),
            ("Spend limit", spend),
        ] {
            let Some(window) = window else {
                continue;
            };
            if report.is_empty() {
                report.push_str("Usage limits\n");
            } else {
                report.push('\n');
            }
            let _ = write!(report, "{title:<12}");
            if bars {
                let length = 16;
                let used = (window.used_percentage.clamp(0.0, 100.0) * length as f64 / 100.0)
                    .round() as usize;
                let _ = write!(
                    report,
                    "[{}{}] ",
                    "#".repeat(used),
                    "-".repeat(length - used)
                );
            }
            let _ = write!(
                report,
                "{:.1}% used · resets in {}",
                window.used_percentage,
                crate::activity::duration(window.resets_at - now)
            );
        }
        report
    }
}

pub(crate) fn prepend_account_usage(report: String, account: &str) -> String {
    if account.is_empty() {
        report
    } else {
        format!("{account}\n\n{report}")
    }
}

fn append_spend_details(report: &mut String, details: SpendLimitDetails) {
    let period = match details.period {
        "daily" => "today",
        "weekly" => "this week",
        _ => "this month",
    };
    let _ = write!(
        report,
        "\n  Estimated spend {period} ${:.2} / ${:.2}",
        details.used_usd, details.limit_usd
    );
}

fn append_uncapped_spend(report: &mut String, today_usd: f64, week_usd: f64, month_usd: f64) {
    if !report.is_empty() {
        report.push_str("\n\n");
    }
    let _ = write!(
        report,
        "Estimated spend (UTC)\n${today_usd:.2} today · ${week_usd:.2} this week · ${month_usd:.2} this month"
    );
}

fn append_failure(report: &mut String, rate_limited: bool, last_known: Option<Duration>) {
    if !report.is_empty() {
        report.push_str("\n\n");
    }
    report.push_str(if rate_limited {
        "Account usage requests are rate-limited."
    } else {
        "Account usage is temporarily unavailable."
    });
    if let Some(age) = last_known {
        let _ = write!(
            report,
            "\nShowing last-known usage · {} old.",
            crate::activity::duration(age.as_secs())
        );
    }
}
