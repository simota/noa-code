use std::io;

use futures_util::stream::{FuturesUnordered, StreamExt};

use super::Candidate;
use crate::settings;

const AUTO_CONNECT: &str = "CLAUDE_CODE_AUTO_CONNECT_IDE";

fn is_editor_terminal() -> bool {
    std::env::var("TERM_PROGRAM").as_deref() == Ok("vscode")
        || std::env::var("TERMINAL_EMULATOR")
            .ok()
            .is_some_and(|value| value.contains("JetBrains"))
        || std::env::var("FORCE_CODE_TERMINAL").is_ok_and(|value| settings::enabled_switch(&value))
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Startup {
    pub(super) preferred_port: Option<u16>,
}

impl Startup {
    pub(super) fn from_environment(
        explicit: bool,
        interactive: bool,
        auto_connect_ide: bool,
    ) -> Option<Self> {
        let auto = std::env::var(AUTO_CONNECT).ok();
        let enabled = std::env::var("ENABLE_IDE_INTEGRATION").ok();
        let port = std::env::var("CLAUDE_CODE_SSE_PORT").ok();
        let editor_terminal = interactive && is_editor_terminal();
        Self::requested_with_auto_connect(
            explicit,
            auto.as_deref(),
            enabled.as_deref(),
            port.as_deref(),
            editor_terminal,
            interactive && auto_connect_ide,
        )
    }

    #[cfg(test)]
    pub(super) fn requested(
        explicit: bool,
        auto: Option<&str>,
        enabled: Option<&str>,
        port: Option<&str>,
        editor_terminal: bool,
    ) -> Option<Self> {
        Self::requested_with_auto_connect(explicit, auto, enabled, port, editor_terminal, false)
    }

    pub(super) fn requested_with_auto_connect(
        explicit: bool,
        auto: Option<&str>,
        enabled: Option<&str>,
        port: Option<&str>,
        editor_terminal: bool,
        auto_connect_external: bool,
    ) -> Option<Self> {
        let preferred_port = port
            .and_then(|port| port.trim().parse::<u16>().ok())
            .filter(|&port| port != 0);
        let switched_off = |value: &str| {
            ["0", "false", "no", "off"]
                .iter()
                .any(|disabled| value.trim().eq_ignore_ascii_case(disabled))
        };
        let disabled = enabled.is_some_and(switched_off);
        let auto = auto.and_then(|value| {
            if settings::enabled_switch(value) {
                Some(true)
            } else {
                switched_off(value).then_some(false)
            }
        });
        (explicit
            || auto == Some(true)
            || auto.is_none()
                && !disabled
                && (preferred_port.is_some()
                    || editor_terminal
                    || auto_connect_external
                    || enabled.is_some_and(settings::enabled_switch)))
        .then_some(Self { preferred_port })
    }
}

pub(super) async fn startup_connection<T, F>(
    mut candidates: Vec<Candidate>,
    preferred: Option<u16>,
    connect: impl Fn(Candidate) -> F,
) -> Option<T>
where
    F: Future<Output = io::Result<T>>,
{
    if let Some(index) = preferred.and_then(|port| {
        candidates
            .iter()
            .position(|candidate| candidate.port == port)
    }) && let Ok(connected) = connect(candidates.remove(index)).await
    {
        return Some(connected);
    }
    let mut connecting: FuturesUnordered<_> = candidates.into_iter().map(connect).collect();
    let mut connected = None;
    while let Some(result) = connecting.next().await {
        if let Ok(candidate) = result
            && connected.replace(candidate).is_some()
        {
            return None;
        }
    }
    connected
}
