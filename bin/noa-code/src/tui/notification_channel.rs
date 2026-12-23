use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use crate::settings::DirectorySettings;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotificationChannel {
    None,
    Bell,
    #[cfg(target_os = "macos")]
    AppleTerminal,
    SshAuto,
    ITerm,
    ITermWithBell,
    Kitty,
    Ghostty,
}

impl NotificationChannel {
    pub(crate) async fn from_preference(preferred: &str) -> Self {
        if preferred == "auto" && in_tmux() {
            return Self::from_tmux().await.unwrap_or(Self::None);
        }
        let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
        let terminal = std::env::var("TERM").unwrap_or_default();
        let channel = Self::resolve(preferred, &program, &terminal);
        if channel == Self::None
            && preferred == "auto"
            && std::env::var_os("SSH_TTY").is_some_and(|tty| !tty.is_empty())
            && io::stdin().is_terminal()
            && io::stderr().is_terminal()
        {
            super::terminal_events::request_version();
            return Self::SshAuto;
        }
        channel
    }

    async fn from_tmux() -> Option<Self> {
        let pane = std::env::var("TMUX_PANE").ok()?;
        if !crate::team_panes::valid_pane_id(&pane) {
            return None;
        }
        let output = tokio::time::timeout(
            Duration::from_millis(300),
            tokio::process::Command::new("tmux")
                .args([
                    "display-message",
                    "-p",
                    "-t",
                    &pane,
                    "#{allow-passthrough}|#{client_termtype}|#{client_termname}",
                ])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        let response = output.status.success().then_some(output.stdout)?;
        Self::tmux_channel(std::str::from_utf8(&response).ok()?)
    }

    fn tmux_channel(response: &str) -> Option<Self> {
        let mut fields = response.trim_end_matches(['\r', '\n']).splitn(3, '|');
        if !matches!(fields.next(), Some("on" | "all" | "1")) {
            return None;
        }
        let reported = fields.next()?;
        let term = fields.next()?;
        Self::from_terminal_version(reported).or(match term {
            "xterm-ghostty" => Some(Self::Ghostty),
            "xterm-kitty" => Some(Self::Kitty),
            _ => None,
        })
    }

    fn from_terminal_version(version: &str) -> Option<Self> {
        let program = version.split([' ', '(']).next()?;
        match program.to_ascii_lowercase().as_str() {
            "iterm2" => Some(Self::ITerm),
            "ghostty" => Some(Self::Ghostty),
            "kitty" => Some(Self::Kitty),
            _ => None,
        }
    }

    fn resolve(preferred: &str, program: &str, terminal: &str) -> Self {
        match preferred {
            "terminal_bell" => Self::Bell,
            "iterm2" => Self::ITerm,
            "iterm2_with_bell" => Self::ITermWithBell,
            "kitty" => Self::Kitty,
            "ghostty" => Self::Ghostty,
            #[cfg(target_os = "macos")]
            "auto" if program == "Apple_Terminal" => Self::AppleTerminal,
            "auto" if program == "iTerm.app" => Self::ITerm,
            "auto" if terminal == "xterm-kitty" => Self::Kitty,
            "auto" if program == "ghostty" || terminal == "xterm-ghostty" => Self::Ghostty,
            _ => Self::None,
        }
    }

    fn sequence(self, message: &str, tmux: bool) -> String {
        if self == Self::None {
            return String::new();
        }
        if self == Self::Bell {
            return "\x07".into();
        }
        let message = super::safe_text(message).replace(['\n', '\t'], " ");
        let message = super::clip_with_ellipsis(&message, 200);
        let sequence = match self {
            Self::ITerm | Self::ITermWithBell => format!("\x1b]9;{message}\x07"),
            Self::Kitty => format!("\x1b]99;;{message}\x1b\\"),
            Self::Ghostty => format!("\x1b]777;notify;noa-code;{message}\x07"),
            #[cfg(target_os = "macos")]
            Self::AppleTerminal => unreachable!("handled by send"),
            Self::SshAuto => unreachable!("handled by send"),
            Self::None | Self::Bell => unreachable!("handled without OSC"),
        };
        let mut sequence = if tmux {
            format!("\x1bPtmux;{}\x1b\\", sequence.replace('\x1b', "\x1b\x1b"))
        } else {
            sequence
        };
        if self == Self::ITermWithBell {
            sequence.push('\x07');
        }
        sequence
    }

    pub(crate) fn send(self, message: &str) {
        if self == Self::SshAuto {
            if let Some(channel) =
                super::terminal_events::terminal_version(Self::from_terminal_version)
            {
                channel.send(message);
            }
            return;
        }
        #[cfg(target_os = "macos")]
        if self == Self::AppleTerminal {
            if super::apple_terminal::silent_bell(&mut std::process::Command::new(
                "/usr/bin/osascript",
            )) {
                Self::Bell.send(message);
            }
            return;
        }
        let sequence = self.sequence(message, in_tmux());
        if !sequence.is_empty() {
            let _ = io::stderr().lock().write_all(sequence.as_bytes());
        }
    }
}

fn in_tmux() -> bool {
    std::env::var_os("TMUX").is_some_and(|value| !value.is_empty())
}

pub(crate) struct PendingNotification {
    kind: &'static str,
    generation: u64,
    hooks: bool,
    from_mcp_hook: bool,
}

impl PendingNotification {
    pub(crate) fn new(
        directories: &DirectorySettings,
        kind: &'static str,
        channel: NotificationChannel,
    ) -> Option<Self> {
        let from_mcp_hook = noa_code_tools::mcp::hook_request_active();
        let hooks = !directories.hooks_disabled()
            && directories
                .turn_hooks(crate::sdk_hooks::NOTIFICATION, kind)
                .any(|hook| hook.enabled() && !(from_mcp_hook && hook.is_mcp_tool()));
        (hooks || channel != NotificationChannel::None).then(|| Self {
            kind,
            generation: directories.hook_session_generation(),
            hooks,
            from_mcp_hook,
        })
    }

    pub(crate) fn send(
        self,
        directories: &DirectorySettings,
        cwd: &Path,
        channel: NotificationChannel,
        message: &str,
    ) {
        if self.generation != directories.hook_session_generation() {
            return;
        }
        channel.send(message);
        if self.hooks {
            directories.notify_hook_with_origin(
                cwd,
                self.kind,
                message.to_owned(),
                self.from_mcp_hook,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{NotificationChannel, PendingNotification};
    use crate::settings::DirectorySettings;

    #[test]
    fn a_terminal_channel_can_schedule_a_notice_without_hooks_or_a_hook_session() {
        let directories = DirectorySettings::default();
        assert!(directories.current_session_id().is_none());
        for kind in [
            "idle_prompt",
            "permission_prompt",
            "elicitation_dialog",
            "elicitation_url_dialog",
        ] {
            assert!(
                PendingNotification::new(&directories, kind, NotificationChannel::Bell).is_some()
            );
            assert!(
                PendingNotification::new(&directories, kind, NotificationChannel::None).is_none()
            );
        }
    }

    #[tokio::test]
    async fn hooks_can_run_with_terminal_alerts_disabled_and_never_reach_a_replaced_session() {
        let work = noa_code_tools::tempdir().unwrap();
        let cwd = work.path();
        let mut directories = DirectorySettings::default();
        directories.configure_hooks(
            serde_json::json!({"hooks":{"Notification":[{"matcher":"permission_prompt","hooks":[
                {"type":"command","command":"true"}
            ]}]}})
            .as_object()
            .unwrap(),
            true,
            cwd,
        );
        directories
            .start_session(None, Some("session"), false, false)
            .unwrap();
        let (callback, mut events) = tokio::sync::mpsc::unbounded_channel();
        directories.set_observer_callback_input(callback);
        let stale =
            PendingNotification::new(&directories, "permission_prompt", NotificationChannel::None)
                .unwrap();

        directories
            .start_session(None, Some("session"), false, false)
            .unwrap();
        stale.send(
            &directories,
            cwd,
            NotificationChannel::None,
            "Stale request",
        );
        assert!(events.try_recv().is_err());

        let current =
            PendingNotification::new(&directories, "permission_prompt", NotificationChannel::None)
                .unwrap();
        current.send(
            &directories,
            cwd,
            NotificationChannel::None,
            "Current request",
        );
        let event = events.try_recv().unwrap();
        assert_eq!(event["notification_type"], "permission_prompt");
        assert_eq!(event["message"], "Current request");
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn tmux_auto_uses_only_supported_clients_with_passthrough() {
        for (reply, sequence) in [
            (
                "on|ghostty 1.3.2|xterm-256color\n",
                "\x1bPtmux;\x1b\x1b]777;notify;noa-code;msg\x07\x1b\\",
            ),
            (
                "all|kitty(0.46.2)|xterm-256color\r\n",
                "\x1bPtmux;\x1b\x1b]99;;msg\x1b\x1b\\\x1b\\",
            ),
            (
                "1|iTerm2 3.6.9|xterm-256color\n",
                "\x1bPtmux;\x1b\x1b]9;msg\x07\x1b\\",
            ),
            (
                "on||xterm-kitty\n",
                "\x1bPtmux;\x1b\x1b]99;;msg\x1b\x1b\\\x1b\\",
            ),
        ] {
            assert_eq!(
                NotificationChannel::tmux_channel(reply)
                    .unwrap()
                    .sequence("msg", true),
                sequence
            );
        }
        for reply in [
            "off|ghostty 1.3.2|xterm-ghostty\n",
            "0|ghostty 1.3.2|xterm-ghostty\n",
            "|ghostty 1.3.2|xterm-ghostty\n",
            "on|WezTerm 20261001|xterm-256color\n",
            "on||\n",
            "on|xterm-kitty\n",
        ] {
            assert!(NotificationChannel::tmux_channel(reply).is_none());
        }
    }

    #[test]
    fn apple_terminal_auto_checks_the_profile_and_explicit_preferences_take_priority() {
        #[cfg(target_os = "macos")]
        let channel = NotificationChannel::AppleTerminal;
        #[cfg(not(target_os = "macos"))]
        let channel = NotificationChannel::None;
        assert!(
            NotificationChannel::resolve("auto", "Apple_Terminal", "xterm-256color") == channel
        );
        assert!(
            NotificationChannel::resolve("terminal_bell", "Apple_Terminal", "xterm-256color")
                == NotificationChannel::Bell
        );
        assert!(
            NotificationChannel::resolve(
                "notifications_disabled",
                "Apple_Terminal",
                "xterm-256color"
            ) == NotificationChannel::None
        );
    }

    #[test]
    fn notification_channels_respect_preferences_and_escape_control_text() {
        assert_eq!(
            NotificationChannel::resolve("notifications_disabled", "ghostty", "xterm-ghostty")
                .sequence("msg", false),
            ""
        );
        assert_eq!(
            NotificationChannel::resolve("terminal_bell", "iTerm.app", "xterm")
                .sequence("msg", true),
            "\x07"
        );
        assert_eq!(
            NotificationChannel::resolve("auto", "iTerm.app", "xterm")
                .sequence("one\n\x07\x1b[31mtwo", false),
            "\x1b]9;one [31mtwo\x07"
        );
        assert_eq!(
            NotificationChannel::resolve("auto", "", "xterm-kitty").sequence("msg", false),
            "\x1b]99;;msg\x1b\\"
        );
        assert_eq!(
            NotificationChannel::resolve("iterm2_with_bell", "", "tmux-256color")
                .sequence("msg", true),
            "\x1bPtmux;\x1b\x1b]9;msg\x07\x1b\\\x07"
        );
        assert_eq!(
            NotificationChannel::resolve("ghostty", "", "tmux-256color").sequence("msg", true),
            "\x1bPtmux;\x1b\x1b]777;notify;noa-code;msg\x07\x1b\\"
        );
    }
}
