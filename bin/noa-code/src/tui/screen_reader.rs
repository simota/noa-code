use std::io::{self, Write};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use noa_code_agent::InterceptedToolRun;
use noa_code_core::ToolDisposition;
use serde_json::{Map, Value};

const SETTING: &str = "axScreenReader";
const ENABLED: &str = "CLAUDE_AX_SCREEN_READER";
const STARTUP_QUIET: &str = "CLAUDE_AX_STARTUP_QUIET_MS";
static ACTIVE: OnceLock<bool> = OnceLock::new();

#[derive(Default)]
pub(crate) struct Options {
    setting: Option<bool>,
    environment: Option<String>,
    startup_quiet: Option<String>,
}

pub(crate) enum Preference {
    On(&'static str),
    Off,
    Unset,
}

impl Options {
    pub(crate) fn apply(&mut self, layer: &Map<String, Value>) {
        if let Some(value) = layer.get(SETTING).and_then(Value::as_bool) {
            self.setting = Some(value);
        }
        let environment = layer.get("env").and_then(Value::as_object);
        if let Some(value) = environment
            .and_then(|env| env.get(ENABLED))
            .and_then(Value::as_str)
        {
            self.environment = Some(value.to_owned());
        }
        if let Some(value) = environment
            .and_then(|env| env.get(STARTUP_QUIET))
            .and_then(Value::as_str)
        {
            self.startup_quiet = Some(value.to_owned());
        }
    }

    fn preference(&self, flag: bool, shell: Option<&str>) -> Preference {
        if flag {
            return Preference::On("flag");
        }
        match self.environment.as_deref().or(shell).and_then(toggle) {
            Some(true) => Preference::On("env"),
            Some(false) => Preference::Off,
            None => match self.setting {
                Some(true) => Preference::On("settings"),
                Some(false) => Preference::Off,
                None => Preference::Unset,
            },
        }
    }

    pub(crate) fn start(self, flag: bool) -> Preference {
        let shell = std::env::var(ENABLED).ok();
        let preference = self.preference(flag, shell.as_deref());
        let _ = ACTIVE.set(matches!(preference, Preference::On(_)));
        if let Preference::On(source) = preference {
            eprintln!("[Screen Reader Mode: on via {source}]");
            let _ = io::stderr().flush();
            let quiet = self
                .startup_quiet
                .or_else(|| std::env::var(STARTUP_QUIET).ok());
            let quiet = quiet.as_deref().and_then(|value| value.parse::<u64>().ok());
            let wait = Duration::from_millis(quiet.unwrap_or(3_000).min(600_000));
            if !wait.is_zero()
                && let Ok(_mode) = super::InputMode::enter_mode(None)
            {
                let _ = super::event::poll(wait);
            }
        }
        preference
    }
}

fn toggle(value: &str) -> Option<bool> {
    if crate::settings::enabled_switch(value) {
        return Some(true);
    }
    ["0", "false", "no", "off"]
        .iter()
        .any(|off| value.trim().eq_ignore_ascii_case(off))
        .then_some(false)
}

pub(crate) fn enabled() -> bool {
    ACTIVE.get().copied().unwrap_or(false)
}

pub(crate) fn prepark() {
    if enabled() {
        let _ = prepark_on(
            &mut io::stderr(),
            super::terminal_options::options().prepark,
        );
    }
}

fn prepark_on(out: &mut impl Write, wait: Duration) -> io::Result<()> {
    if wait.is_zero() {
        return Ok(());
    }
    out.write_all(b"\r")?;
    out.flush()?;
    std::thread::sleep(wait);
    Ok(())
}

pub(crate) fn observe_tool_run(run: InterceptedToolRun<'_>) -> InterceptedToolRun<'_> {
    Box::pin(async move {
        let started = Instant::now();
        let ((output, path, metadata), permission_wait) =
            noa_code_tools::measure_permission_wait(run).await;
        let elapsed = started
            .elapsed()
            .saturating_sub(permission_wait.max(metadata.permission_duration));
        if matches!(output.disposition, ToolDisposition::Completed(_))
            && elapsed > Duration::from_secs(5)
        {
            super::notification_channel::NotificationChannel::Bell.send("");
        }
        (output, path, metadata)
    })
}

#[cfg(target_os = "macos")]
pub(super) fn preserve_terminal_bell() -> bool {
    ACTIVE
        .get()
        .copied()
        .unwrap_or_else(|| std::env::var(ENABLED).ok().as_deref().and_then(toggle) == Some(true))
}

pub(crate) fn requested_in_project(layer: &Map<String, Value>) -> bool {
    layer.get(SETTING).and_then(Value::as_bool) == Some(true)
        || layer
            .get("env")
            .and_then(|env| env.get(ENABLED))
            .and_then(Value::as_str)
            .and_then(toggle)
            == Some(true)
}

pub(super) enum MenuShortcut {
    SessionOnly,
    Stop,
}

pub(super) fn print_menu_entries<'a>(
    entries: impl IntoIterator<Item = &'a str>,
    selected: Option<usize>,
) {
    for (index, entry) in entries.into_iter().enumerate() {
        let selected = if selected == Some(index) {
            "(selected) "
        } else {
            ""
        };
        let entry = super::safe_text(&entry.split_whitespace().collect::<Vec<_>>().join(" "));
        eprintln!("{}. {selected}{entry}", index + 1);
    }
}

pub(super) fn numbered_choice(
    count: usize,
    shortcut: Option<MenuShortcut>,
) -> io::Result<Option<(usize, bool)>> {
    if count == 0 {
        return Ok(None);
    }
    let prefix = match shortcut {
        Some(MenuShortcut::SessionOnly) => {
            eprintln!("Type s NUMBER to use the choice for this session only.");
            Some("s ")
        }
        Some(MenuShortcut::Stop) => {
            eprintln!("Type x NUMBER to stop or dismiss a task.");
            Some("x ")
        }
        None => None,
    };
    loop {
        eprint!("Select with numbers [1-{count}]. Press Enter to submit or Escape to cancel: ");
        io::stderr().flush()?;
        let mut line = String::new();
        if super::read_terminal_line(&io::stdin(), &mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim();
        let alternative = prefix.and_then(|prefix| line.strip_prefix(prefix));
        let number = alternative.unwrap_or(line).trim();
        if let Ok(number) = number.parse::<usize>()
            && (1..=count).contains(&number)
        {
            if alternative.is_some() && number == 1 && matches!(shortcut, Some(MenuShortcut::Stop))
            {
                eprintln!("Choose the number of a task to stop or dismiss.");
                continue;
            }
            return Ok(Some((number - 1, alternative.is_some())));
        }
        eprintln!("Choose a number from 1 to {count}.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepark_holds_the_cursor_at_the_line_start_only_when_configured() {
        let mut out = Vec::new();
        prepark_on(&mut out, Duration::ZERO).unwrap();
        assert!(out.is_empty());
        let started = Instant::now();
        prepark_on(&mut out, Duration::from_millis(30)).unwrap();
        assert_eq!(out, b"\r");
        assert!(started.elapsed() >= Duration::from_millis(30));
    }

    #[test]
    fn reader_startup_uses_flag_then_environment_then_setting() {
        let mut options = Options {
            setting: Some(true),
            ..Options::default()
        };
        assert!(matches!(
            options.preference(false, None),
            Preference::On("settings")
        ));
        assert!(matches!(
            options.preference(false, Some("1")),
            Preference::On("env")
        ));
        assert!(matches!(
            options.preference(false, Some("0")),
            Preference::Off
        ));
        assert!(matches!(
            options.preference(true, Some("0")),
            Preference::On("flag")
        ));
        let overrides = serde_json::json!({"env": {"CLAUDE_AX_SCREEN_READER": "1"}});
        options.apply(overrides.as_object().unwrap());
        assert!(matches!(
            options.preference(false, Some("0")),
            Preference::On("env")
        ));
    }
}
