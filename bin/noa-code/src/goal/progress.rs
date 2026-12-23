use std::sync::Arc;
use std::time::{Duration, Instant};

use noa_code_agent::GoalEvaluation;
use noa_code_core::TokenUsage;

use super::status::{status_of, status_with_progress};

const RETRY_LIMIT: u32 = 3;

pub(super) struct Progress {
    pub(super) condition: Option<Arc<str>>,
    pub(super) started: Instant,
    pub(super) started_unix_ms: Option<u64>,
    pub(super) evaluated: usize,
    pub(super) seen: usize,
    pub(super) without_tools: usize,
    pub(super) tokens: u64,
    pub(super) latest: Option<String>,
    pub(super) resolved: Option<Resolution>,
    pub(super) checkin: Option<Instant>,
    pub(super) checkin_backoff: u32,
    pub(super) idle_checkins: u32,
    pub(super) retry_at: Option<Instant>,
    pub(super) retries: u32,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            condition: None,
            started: Instant::now(),
            started_unix_ms: crate::wall_clock::unix_millis(),
            evaluated: 0,
            seen: 0,
            without_tools: 0,
            tokens: 0,
            latest: None,
            resolved: None,
            checkin: None,
            checkin_backoff: 1,
            idle_checkins: 0,
            retry_at: None,
            retries: 0,
        }
    }
}

impl Progress {
    pub(super) fn status(&self) -> Option<String> {
        let condition = self.condition.as_deref()?;
        Some(status_with_progress(
            status_of(Some(condition)),
            self.started.elapsed().as_secs(),
            self.tokens,
            self.latest
                .as_deref()
                .map(|reason| (self.evaluated, reason)),
        ))
    }

    pub(super) fn record_tokens(&mut self, usage: &TokenUsage) {
        self.tokens = crate::usage_view::counts(usage)
            .into_iter()
            .fold(self.tokens, u64::saturating_add);
    }

    pub(super) fn background_finished(&mut self) {
        self.checkin = None;
        self.checkin_backoff = 1;
    }

    pub(super) fn checkin_due(&mut self, now: Instant, interval: Duration) -> bool {
        let Some(deadline) = self.checkin.or_else(|| now.checked_add(interval)) else {
            return false;
        };
        if deadline > now {
            self.checkin = Some(deadline);
            return false;
        }
        self.checkin_backoff = (self.checkin_backoff * 2).min(4);
        self.checkin = now.checked_add(interval * self.checkin_backoff);
        true
    }

    pub(super) fn retry(&mut self, now: Instant) -> Option<Duration> {
        if self.retries == RETRY_LIMIT {
            return None;
        }
        let delay = Duration::from_secs(5 << self.retries);
        self.retries += 1;
        self.retry_at = now.checked_add(delay);
        Some(delay)
    }
}

pub(super) enum Resolution {
    Evaluated(GoalEvaluation),
    Unrecoverable,
}
