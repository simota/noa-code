use std::time::Duration;

use futures_util::future::BoxFuture;
use noa_code_core::ModelError;

pub type Sleep = fn(Duration) -> BoxFuture<'static, ()>;

#[derive(Clone, Copy)]
pub struct Retry {
    pub attempts: u32,
    pub sleep: Sleep,
    pub overloaded_backoff: Option<Backoff>,
    pub watchdog: Option<RetryWatchdog>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub base: Duration,
    pub max: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryWatchdog {
    pub max_wait: Option<Duration>,
}

pub const MAX_RETRIES_ENV: &str = "CLAUDE_CODE_MAX_RETRIES";
pub const OVERLOADED_BASE_DELAY_ENV: &str = "CLAUDE_CODE_OVERLOADED_RETRY_BASE_DELAY_MS";
pub const OVERLOADED_MAX_DELAY_ENV: &str = "CLAUDE_CODE_OVERLOADED_RETRY_MAX_DELAY_MS";
pub const RETRY_WATCHDOG_ENV: &str = "CLAUDE_CODE_RETRY_WATCHDOG";
pub const RETRY_WATCHDOG_MAX_WAIT_ENV: &str = "CLAUDE_CODE_RETRY_WATCHDOG_MAX_WAIT_MS";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Capacity {
    Overloaded,
    RateLimited,
}

impl Capacity {
    pub(crate) fn of(error: &ModelError) -> Option<Self> {
        match error {
            ModelError::Http { status: 529, .. } => Some(Self::Overloaded),
            ModelError::Http {
                status: 429, body, ..
            } if !body.contains("spend_limit_reached") => Some(Self::RateLimited),
            ModelError::Unavailable(detail) if detail.starts_with("overloaded_error") => {
                Some(Self::Overloaded)
            }
            ModelError::Unavailable(detail) if detail.starts_with("rate_limit_error") => {
                Some(Self::RateLimited)
            }
            _ => None,
        }
    }
}

impl Retry {
    pub const ATTEMPTS: u32 = 11;
    const WATCHDOG_DEFAULT_ATTEMPTS: u32 = 301;
    const MAX_RETRIES_CAP: u64 = 15;

    pub fn new(sleep: Sleep) -> Self {
        Self {
            attempts: Self::ATTEMPTS,
            sleep,
            overloaded_backoff: None,
            watchdog: None,
        }
    }

    pub fn configured(mut self, lookup: impl Fn(&str) -> Option<String>) -> Self {
        let watchdog = lookup(RETRY_WATCHDOG_ENV)
            .as_deref()
            .and_then(noa_code_core::env::switch)
            .unwrap_or(false);
        if let Some(retries) = lookup(MAX_RETRIES_ENV)
            .as_deref()
            .and_then(noa_code_core::env::number)
        {
            let retries = if watchdog {
                retries.min(u64::from(u32::MAX - 1))
            } else {
                retries.min(Self::MAX_RETRIES_CAP)
            };
            self.attempts = u32::try_from(retries).unwrap_or(u32::MAX - 1) + 1;
        } else if watchdog {
            self.attempts = Self::WATCHDOG_DEFAULT_ATTEMPTS;
        }
        let plain = |name, range: std::ops::RangeInclusive<u64>| {
            lookup(name)
                .as_deref()
                .and_then(noa_code_core::env::plain_number)
                .filter(|value| range.contains(value))
                .map(Duration::from_millis)
        };
        let base = plain(OVERLOADED_BASE_DELAY_ENV, 500..=32_000);
        let max = plain(OVERLOADED_MAX_DELAY_ENV, 32_000..=300_000);
        self.overloaded_backoff = (base.is_some() || max.is_some()).then(|| Backoff {
            base: base.unwrap_or(Duration::from_millis(500)),
            max: max.unwrap_or(Duration::from_millis(32_000)),
        });
        self.watchdog = watchdog.then(|| RetryWatchdog {
            max_wait: lookup(RETRY_WATCHDOG_MAX_WAIT_ENV)
                .as_deref()
                .and_then(noa_code_core::env::plain_number)
                .filter(|value| *value > 0)
                .map(Duration::from_millis),
        });
        self
    }

    pub(crate) fn delay(&self, error: &ModelError, attempt: u32) -> Duration {
        let backoff = match self.overloaded_backoff {
            Some(backoff)
                if self.watchdog.is_none() && Capacity::of(error) == Some(Capacity::Overloaded) =>
            {
                backoff
                    .base
                    .saturating_mul(1 << attempt.saturating_sub(1).min(16))
                    .min(backoff.max)
            }
            _ => Duration::from_secs(1 << attempt.min(6)),
        };
        error.retry_after().map_or(backoff, |after| {
            if self.overloaded_backoff.is_some() {
                after.max(backoff)
            } else {
                after
            }
        })
    }

    pub(crate) fn may_retry(&self, error: &ModelError, attempt: u32, waited: Duration) -> bool {
        if let (Some(watchdog), Some(_)) = (self.watchdog, Capacity::of(error)) {
            return watchdog.max_wait.is_none_or(|limit| waited < limit);
        }
        attempt < self.attempts
    }
}

pub struct Failure {
    pub error: ModelError,
    pub attempts: u32,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.attempts > 1 {
            write!(f, "{} (after {} attempts)", self.error, self.attempts)
        } else {
            write!(f, "{}", self.error)
        }
    }
}
