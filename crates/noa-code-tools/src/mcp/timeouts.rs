use std::io;
use std::time::Duration;

use super::{AbortedToolCall, ReconnectMode};

pub(super) async fn wait_for_deadline(deadline: Option<tokio::time::Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    } else {
        std::future::pending::<()>().await;
    }
}

pub(super) fn stopped_tool_call() -> io::Error {
    io::Error::new(
        io::ErrorKind::Interrupted,
        AbortedToolCall {
            stopped: true,
            cancelled: false,
        },
    )
}

pub(super) fn tool_idle_timeout(
    mode: ReconnectMode,
    per_server: Option<u64>,
    configured_idle: Option<u64>,
) -> Option<Duration> {
    let default = match mode {
        ReconnectMode::Manual => return None,
        ReconnectMode::Stdio => 30 * 60 * 1000,
        ReconnectMode::Http | ReconnectMode::WebSocket => 5 * 60 * 1000,
    };
    let idle = configured_idle.unwrap_or(default);
    (idle != 0).then(|| {
        Duration::from_millis(
            idle.max(
                per_server
                    .filter(|limit| *limit >= 1000)
                    .unwrap_or_default(),
            ),
        )
    })
}

pub(super) fn configured_tool_timeout(per_server: Option<u64>) -> Option<Duration> {
    per_server
        .filter(|limit| *limit >= 1000)
        .or_else(|| env_millis("MCP_TOOL_TIMEOUT").filter(|limit| *limit > 0))
        .map(|limit| Duration::from_millis(limit.max(1000)))
}

pub fn http_request_timeout(per_server: Option<u64>) -> Duration {
    Duration::from_secs(60)
        .max(startup_timeout())
        .max(configured_tool_timeout(per_server).unwrap_or_default())
}

pub(super) fn env_millis(variable: &str) -> Option<u64> {
    std::env::var(variable).ok()?.parse().ok()
}

pub(super) fn startup_timeout() -> Duration {
    startup_timeout_from(std::env::var("MCP_TIMEOUT").ok().as_deref())
}

pub fn startup_timeout_from(value: Option<&str>) -> Duration {
    Duration::from_millis(
        value
            .and_then(|value| value.parse().ok())
            .filter(|value| *value > 0)
            .unwrap_or(30_000),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_startup_timeout_of_zero_or_an_invalid_value_means_the_default() {
        for value in [None, Some("0"), Some(""), Some("-1"), Some("soon")] {
            assert_eq!(startup_timeout_from(value), Duration::from_secs(30));
        }
        assert_eq!(startup_timeout_from(Some("1")), Duration::from_millis(1));
    }
}
