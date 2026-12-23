use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

pub(crate) const STALL_TIMEOUT_ENV: &str = "CLAUDE_ASYNC_AGENT_STALL_TIMEOUT_MS";
const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(600);

pub(crate) fn stall_timeout(lookup: impl Fn(&str) -> Option<String>) -> Duration {
    lookup(STALL_TIMEOUT_ENV)
        .as_deref()
        .and_then(noa_code_core::env::number)
        .filter(|millis| *millis > 0)
        .map_or_else(
            || {
                noa_code_anthropic::TimeoutSettings::from_lookup(&lookup)
                    .resolve(noa_code_anthropic::Connection::Direct, 0)
                    .event_idle
                    .map_or(DEFAULT_STALL_TIMEOUT, |idle| {
                        idle.max(DEFAULT_STALL_TIMEOUT)
                    })
            },
            Duration::from_millis,
        )
}

#[derive(Clone)]
pub(crate) struct StallWatch {
    timeout: Duration,
    state: Arc<Mutex<Waiting>>,
}

struct Waiting {
    on_model: bool,
    since: Instant,
}

impl StallWatch {
    pub(crate) fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            state: Arc::new(Mutex::new(Waiting {
                on_model: false,
                since: Instant::now(),
            })),
        }
    }

    pub(crate) fn waiting_on_model(&self) {
        *self.state.lock().expect("stall watch") = Waiting {
            on_model: true,
            since: Instant::now(),
        };
    }

    pub(crate) fn progressed(&self) {
        self.state.lock().expect("stall watch").since = Instant::now();
    }

    pub(crate) fn answered(&self) {
        self.state.lock().expect("stall watch").on_model = false;
    }

    pub(crate) async fn stalled(&self) -> Duration {
        loop {
            let wake = {
                let state = self.state.lock().expect("stall watch");
                let deadline = state.since + self.timeout;
                if state.on_model && Instant::now() >= deadline {
                    return self.timeout;
                }
                if state.on_model {
                    deadline
                } else {
                    Instant::now() + self.timeout
                }
            };
            tokio::time::sleep_until(wake).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stall_timeout_defaults_to_ten_minutes_and_follows_a_longer_stream_timeout() {
        let lookup = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        assert_eq!(stall_timeout(lookup(&[])), Duration::from_secs(600));
        assert_eq!(
            stall_timeout(lookup(&[(STALL_TIMEOUT_ENV, "9e4")])),
            Duration::from_secs(90)
        );
        assert_eq!(
            stall_timeout(lookup(&[("CLAUDE_STREAM_IDLE_TIMEOUT_MS", "900000")])),
            Duration::from_secs(900)
        );
        assert_eq!(
            stall_timeout(lookup(&[
                ("CLAUDE_STREAM_IDLE_TIMEOUT_MS", "900000"),
                ("CLAUDE_ENABLE_STREAM_WATCHDOG", "0"),
            ])),
            Duration::from_secs(600)
        );
    }

    #[tokio::test]
    async fn only_a_silent_model_wait_counts_as_a_stall() {
        let watch = StallWatch::new(Duration::from_millis(80));
        let idle = tokio::time::timeout(Duration::from_millis(200), watch.stalled()).await;
        assert!(idle.is_err(), "a subagent running tools is not stalled");
        watch.waiting_on_model();
        let progressing = async {
            for _ in 0..4 {
                tokio::time::sleep(Duration::from_millis(40)).await;
                watch.progressed();
            }
        };
        tokio::select! {
            _ = progressing => {}
            _ = watch.stalled() => panic!("progress keeps the subagent alive"),
        }
        let started = Instant::now();
        assert_eq!(watch.stalled().await, Duration::from_millis(80));
        assert!(started.elapsed() >= Duration::from_millis(70));
        watch.answered();
        let answered = tokio::time::timeout(Duration::from_millis(200), watch.stalled()).await;
        assert!(answered.is_err());
    }
}
