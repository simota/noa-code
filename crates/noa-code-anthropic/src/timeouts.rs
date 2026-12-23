use std::time::Duration;

use noa_code_core::env;
use tokio::time::Instant;

pub const API_TIMEOUT: &str = "API_TIMEOUT_MS";
pub const FORCE_IDLE_TIMEOUT: &str = "API_FORCE_IDLE_TIMEOUT";
pub const ENABLE_BYTE_WATCHDOG: &str = "CLAUDE_ENABLE_BYTE_WATCHDOG";
pub const ENABLE_BEDROCK_BYTE_WATCHDOG: &str = "CLAUDE_ENABLE_BYTE_WATCHDOG_BEDROCK";
pub const ENABLE_STREAM_WATCHDOG: &str = "CLAUDE_ENABLE_STREAM_WATCHDOG";
pub const STREAM_IDLE_TIMEOUT: &str = "CLAUDE_STREAM_IDLE_TIMEOUT_MS";
pub const BYTE_STREAM_IDLE_TIMEOUT: &str = "CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS";
pub const FIRST_BYTE_TIMEOUT: &str = "CLAUDE_STREAM_FIRST_BYTE_TIMEOUT_MS";

const DEFAULT_API_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_API_TIMEOUT_MS: u64 = 2_147_483_647;
const UNLIMITED_NON_STREAMING: Duration = Duration::from_secs(300);
const BODY_IDLE: Duration = Duration::from_secs(300);
const EVENT_IDLE: Duration = Duration::from_secs(300);
const DIRECT_BYTE_IDLE: Duration = Duration::from_secs(180);
const OTHER_BYTE_IDLE: Duration = Duration::from_secs(300);
const MIN_STREAM_IDLE: Duration = Duration::from_secs(300);
const MAX_STREAM_IDLE: Duration = Duration::from_secs(30 * 60);
const MIN_BYTE_IDLE: Duration = Duration::from_secs(10);
const BODY_BYTES_PER_EXTRA_SECOND: usize = 32 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeoutSettings {
    pub api_timeout: Option<Duration>,
    pub force_idle: Option<bool>,
    pub byte_watchdog: Option<bool>,
    pub bedrock_byte_watchdog: bool,
    pub stream_watchdog: Option<bool>,
    pub stream_idle: Option<Duration>,
    pub byte_stream_idle: Option<Duration>,
    pub first_byte: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connection {
    Direct,
    ClaudeAws,
    Gateway,
    Bedrock,
    OtherCloud,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    pub headers: Option<Duration>,
    pub non_streaming: Duration,
    pub first_byte: Option<Duration>,
    pub byte_idle: Option<Duration>,
    pub event_idle: Option<Duration>,
    pub body_idle: Option<Duration>,
}

impl TimeoutSettings {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let millis = |name| lookup(name).as_deref().and_then(env::number);
        let switch = |name| lookup(name).as_deref().and_then(env::switch);
        Self {
            api_timeout: millis(API_TIMEOUT)
                .map(|value| Duration::from_millis(value.min(MAX_API_TIMEOUT_MS))),
            force_idle: switch(FORCE_IDLE_TIMEOUT),
            byte_watchdog: switch(ENABLE_BYTE_WATCHDOG),
            bedrock_byte_watchdog: switch(ENABLE_BEDROCK_BYTE_WATCHDOG).unwrap_or(false),
            stream_watchdog: switch(ENABLE_STREAM_WATCHDOG),
            stream_idle: millis(STREAM_IDLE_TIMEOUT)
                .filter(|value| *value > 0)
                .map(|value| Duration::from_millis(value).max(MIN_STREAM_IDLE)),
            byte_stream_idle: millis(BYTE_STREAM_IDLE_TIMEOUT)
                .filter(|value| *value > 0)
                .map(|value| Duration::from_millis(value).clamp(MIN_BYTE_IDLE, MAX_STREAM_IDLE)),
            first_byte: millis(FIRST_BYTE_TIMEOUT)
                .filter(|value| *value > 0)
                .map(|value| Duration::from_millis(value).clamp(MIN_BYTE_IDLE, MAX_STREAM_IDLE)),
        }
    }

    pub fn uniform(limit: Duration) -> Self {
        Self {
            api_timeout: Some(limit),
            force_idle: Some(true),
            byte_watchdog: Some(true),
            bedrock_byte_watchdog: true,
            stream_watchdog: Some(true),
            stream_idle: Some(limit),
            byte_stream_idle: Some(limit),
            first_byte: Some(limit),
        }
    }

    pub fn resolve(&self, connection: Connection, body_bytes: usize) -> Timeouts {
        let byte_timeout = self
            .byte_stream_idle
            .or(self.stream_idle.map(|limit| limit.min(MAX_STREAM_IDLE)))
            .unwrap_or(if connection == Connection::Direct {
                DIRECT_BYTE_IDLE
            } else {
                OTHER_BYTE_IDLE
            });
        let byte_watchdog = self.byte_watchdog.unwrap_or(match connection {
            Connection::Direct | Connection::ClaudeAws | Connection::Gateway => true,
            Connection::Bedrock => self.bedrock_byte_watchdog,
            Connection::OtherCloud => false,
        });
        let body_extra = Duration::from_secs((body_bytes / BODY_BYTES_PER_EXTRA_SECOND) as u64);
        Timeouts {
            headers: match self.api_timeout {
                None => Some(DEFAULT_API_TIMEOUT),
                Some(Duration::ZERO) => None,
                limit => limit,
            },
            non_streaming: match self.api_timeout {
                None => DEFAULT_API_TIMEOUT,
                Some(Duration::ZERO) => UNLIMITED_NON_STREAMING,
                Some(limit) => limit,
            },
            first_byte: byte_watchdog.then(|| self.first_byte.unwrap_or(byte_timeout) + body_extra),
            byte_idle: byte_watchdog.then_some(byte_timeout),
            event_idle: self
                .stream_watchdog
                .unwrap_or(true)
                .then(|| self.stream_idle.unwrap_or(EVENT_IDLE)),
            body_idle: self
                .force_idle
                .unwrap_or(!matches!(
                    connection,
                    Connection::Direct | Connection::ClaudeAws
                ))
                .then(|| {
                    self.stream_idle
                        .map_or(BODY_IDLE, |limit| limit.clamp(BODY_IDLE, MAX_STREAM_IDLE))
                }),
        }
    }
}

impl Timeouts {
    pub(crate) fn header_limit(&self) -> Option<Duration> {
        match (self.headers, self.first_byte) {
            (Some(headers), Some(first)) => Some(headers.min(first)),
            (headers, first) => headers.or(first),
        }
    }

    pub(crate) fn error_body_limit(&self) -> Duration {
        self.byte_idle
            .or(self.body_idle)
            .or(self.event_idle)
            .unwrap_or(BODY_IDLE)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stall {
    FirstByte(Duration),
    Bytes(Duration),
    Events(Duration),
}

impl Stall {
    pub(crate) fn message(self) -> String {
        match self {
            Self::FirstByte(limit) => {
                format!(
                    "no data from the API for {}s before the first byte",
                    limit.as_secs_f64()
                )
            }
            Self::Bytes(limit) => format!("no data from the API for {}s", limit.as_secs_f64()),
            Self::Events(limit) => format!(
                "no data from the API for {}s: no stream events arrived, only keep-alive pings",
                limit.as_secs_f64()
            ),
        }
    }
}

pub(crate) struct StreamClock {
    timeouts: Timeouts,
    sent: Instant,
    first_byte_seen: bool,
    last_byte: Instant,
    last_event: Instant,
}

impl StreamClock {
    pub(crate) fn new(timeouts: Timeouts, sent: Instant) -> Self {
        Self {
            timeouts,
            sent,
            first_byte_seen: false,
            last_byte: sent,
            last_event: sent,
        }
    }

    pub(crate) fn next_deadline(&self) -> Option<(Instant, Stall)> {
        let byte_limit = match (self.timeouts.byte_idle, self.timeouts.body_idle) {
            (Some(byte), Some(body)) => Some(byte.min(body)),
            (byte, body) => byte.or(body),
        };
        let first_byte = self
            .timeouts
            .first_byte
            .filter(|_| !self.first_byte_seen)
            .map(|limit| (self.sent + limit, Stall::FirstByte(limit)));
        let bytes = byte_limit
            .filter(|_| self.first_byte_seen || first_byte.is_none())
            .map(|limit| (self.last_byte + limit, Stall::Bytes(limit)));
        let events = self
            .timeouts
            .event_idle
            .map(|limit| (self.last_event + limit, Stall::Events(limit)));
        [first_byte, bytes, events]
            .into_iter()
            .flatten()
            .min_by_key(|(deadline, _)| *deadline)
    }

    pub(crate) fn saw_bytes(&mut self) {
        self.first_byte_seen = true;
        self.last_byte = Instant::now();
    }

    pub(crate) fn saw_event(&mut self) {
        self.last_event = Instant::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(pairs: &[(&str, &str)]) -> TimeoutSettings {
        TimeoutSettings::from_lookup(|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn unset_variables_give_the_documented_defaults_per_connection() {
        let direct = settings(&[]).resolve(Connection::Direct, 0);
        assert_eq!(
            direct,
            Timeouts {
                headers: Some(Duration::from_secs(600)),
                non_streaming: Duration::from_secs(600),
                first_byte: Some(Duration::from_secs(180)),
                byte_idle: Some(Duration::from_secs(180)),
                event_idle: Some(Duration::from_secs(300)),
                body_idle: None,
            }
        );
        let gateway = settings(&[]).resolve(Connection::Gateway, 0);
        assert_eq!(gateway.byte_idle, Some(Duration::from_secs(300)));
        assert_eq!(gateway.body_idle, Some(Duration::from_secs(300)));
        let bedrock = settings(&[]).resolve(Connection::Bedrock, 0);
        assert_eq!(bedrock.byte_idle, None);
        assert_eq!(bedrock.first_byte, None);
        assert_eq!(bedrock.body_idle, Some(Duration::from_secs(300)));
        assert_eq!(
            settings(&[]).resolve(Connection::ClaudeAws, 0).body_idle,
            None
        );
    }

    #[test]
    fn api_timeout_limits_headers_and_zero_removes_the_limit() {
        let set = settings(&[(API_TIMEOUT, "2e3")]).resolve(Connection::Direct, 0);
        assert_eq!(set.headers, Some(Duration::from_secs(2)));
        assert_eq!(set.non_streaming, Duration::from_secs(2));
        let off = settings(&[(API_TIMEOUT, "0")]).resolve(Connection::Direct, 0);
        assert_eq!(off.headers, None);
        assert_eq!(off.non_streaming, Duration::from_secs(300));
        let huge = settings(&[(API_TIMEOUT, "9999999999999")]).resolve(Connection::Direct, 0);
        assert_eq!(huge.headers, Some(Duration::from_millis(2_147_483_647)));
    }

    #[test]
    fn force_idle_timeout_switches_the_body_idle_timeout() {
        let off = settings(&[(FORCE_IDLE_TIMEOUT, "0")]).resolve(Connection::Gateway, 0);
        assert_eq!(off.body_idle, None);
        let on = settings(&[(FORCE_IDLE_TIMEOUT, "1")]).resolve(Connection::Direct, 0);
        assert_eq!(on.body_idle, Some(Duration::from_secs(300)));
        let longer = settings(&[(FORCE_IDLE_TIMEOUT, "1"), (STREAM_IDLE_TIMEOUT, "3600000")])
            .resolve(Connection::Direct, 0);
        assert_eq!(longer.body_idle, Some(Duration::from_secs(1800)));
    }

    #[test]
    fn stream_idle_timeout_is_raised_to_five_minutes_and_byte_level_capped() {
        let low = settings(&[(STREAM_IDLE_TIMEOUT, "1000")]).resolve(Connection::Direct, 0);
        assert_eq!(low.event_idle, Some(Duration::from_secs(300)));
        assert_eq!(low.byte_idle, Some(Duration::from_secs(300)));
        let high = settings(&[(STREAM_IDLE_TIMEOUT, "3600000")]).resolve(Connection::Direct, 0);
        assert_eq!(high.event_idle, Some(Duration::from_secs(3600)));
        assert_eq!(high.byte_idle, Some(Duration::from_secs(1800)));
    }

    #[test]
    fn byte_stream_idle_timeout_takes_precedence_for_the_byte_watchdog_only() {
        let resolved = settings(&[
            (STREAM_IDLE_TIMEOUT, "600000"),
            (BYTE_STREAM_IDLE_TIMEOUT, "1000"),
        ])
        .resolve(Connection::Direct, 0);
        assert_eq!(resolved.byte_idle, Some(Duration::from_secs(10)));
        assert_eq!(resolved.event_idle, Some(Duration::from_secs(600)));
        let capped =
            settings(&[(BYTE_STREAM_IDLE_TIMEOUT, "99999999")]).resolve(Connection::Direct, 0);
        assert_eq!(capped.byte_idle, Some(Duration::from_secs(1800)));
    }

    #[test]
    fn the_bedrock_switch_enables_the_byte_watchdog_on_bedrock_only() {
        let unset = settings(&[]).resolve(Connection::Bedrock, 0);
        assert_eq!((unset.byte_idle, unset.first_byte), (None, None));
        let bedrock = settings(&[
            (ENABLE_BEDROCK_BYTE_WATCHDOG, "1"),
            (STREAM_IDLE_TIMEOUT, "400000"),
        ]);
        let resolved = bedrock.resolve(Connection::Bedrock, 0);
        assert_eq!(resolved.byte_idle, Some(Duration::from_secs(400)));
        assert_eq!(resolved.first_byte, Some(Duration::from_secs(400)));
        assert_eq!(bedrock.resolve(Connection::OtherCloud, 0).byte_idle, None);
        let forced_off = settings(&[
            (ENABLE_BEDROCK_BYTE_WATCHDOG, "1"),
            (ENABLE_BYTE_WATCHDOG, "0"),
        ]);
        assert_eq!(forced_off.resolve(Connection::Bedrock, 0).byte_idle, None);
    }

    #[test]
    fn watchdog_switches_force_each_watchdog() {
        let forced = settings(&[(ENABLE_BYTE_WATCHDOG, "1")]).resolve(Connection::Bedrock, 0);
        assert_eq!(forced.byte_idle, Some(Duration::from_secs(300)));
        let off = settings(&[(ENABLE_BYTE_WATCHDOG, "off")]).resolve(Connection::Direct, 0);
        assert_eq!((off.byte_idle, off.first_byte), (None, None));
        let events = settings(&[(ENABLE_STREAM_WATCHDOG, "0")]).resolve(Connection::Direct, 0);
        assert_eq!(events.event_idle, None);
    }

    #[test]
    fn first_byte_deadline_is_clamped_and_grows_with_the_request_body() {
        let set = settings(&[(FIRST_BYTE_TIMEOUT, "5000")]).resolve(Connection::Direct, 64 * 1024);
        assert_eq!(set.first_byte, Some(Duration::from_secs(12)));
        let unset = settings(&[(BYTE_STREAM_IDLE_TIMEOUT, "60000")]).resolve(Connection::Direct, 0);
        assert_eq!(unset.first_byte, Some(Duration::from_secs(60)));
        assert_eq!(unset.header_limit(), Some(Duration::from_secs(60)));
    }

    #[test]
    fn the_clock_waits_for_the_first_byte_then_bytes_and_events() {
        let timeouts = Timeouts {
            headers: None,
            non_streaming: Duration::from_secs(1),
            first_byte: Some(Duration::from_secs(5)),
            byte_idle: Some(Duration::from_secs(2)),
            event_idle: Some(Duration::from_secs(9)),
            body_idle: None,
        };
        let sent = Instant::now();
        let mut clock = StreamClock::new(timeouts, sent);
        assert_eq!(
            clock.next_deadline(),
            Some((
                sent + Duration::from_secs(5),
                Stall::FirstByte(Duration::from_secs(5))
            ))
        );
        clock.saw_bytes();
        assert!(matches!(clock.next_deadline(), Some((_, Stall::Bytes(_)))));
    }
}
