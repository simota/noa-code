use std::io::{self, Write};
use std::sync::{Mutex, OnceLock};

use crate::{APP, AgentState};

static TAB: Mutex<Option<Tab>> = Mutex::new(None);
static CAPABILITIES: OnceLock<Capabilities> = OnceLock::new();
const CLEAR_STATUS: &str = "\x1b]7501;state=clear\x1b\\";
// https://conemu.github.io/en/AnsiEscapeCodes.html#ConEmu_specific_OSC
const START_PROGRESS: &str = "\x1b]9;4;3;0\x07";
const CLEAR_PROGRESS: &str = "\x1b]9;4;0;0\x07";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Working,
    Permission,
    Question,
    Done,
    Error,
}

impl State {
    fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Error)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Permission | Self::Question => "blocked",
            Self::Done => "done",
            Self::Error => "error",
        }
    }

    fn kind(self) -> Option<&'static str> {
        match self {
            Self::Permission => Some("permission"),
            Self::Question => Some("question"),
            _ => None,
        }
    }

    fn glyph(self) -> &'static str {
        match self {
            Self::Idle | Self::Done => "✓ ",
            Self::Working => "● ",
            Self::Permission | Self::Question | Self::Error => "! ",
        }
    }
}

#[derive(Default)]
struct Capabilities {
    states: Option<String>,
    kinds: Option<String>,
}

impl Capabilities {
    fn parse(fields: &str) -> Self {
        let mut capabilities = Self::default();
        for (key, value) in fields.split(':').filter_map(|field| field.split_once('=')) {
            match key.trim() {
                "states" => capabilities.states = Some(value.trim().to_owned()),
                "kinds" => capabilities.kinds = Some(value.trim().to_owned()),
                _ => (),
            }
        }
        capabilities
    }

    fn report(&self, state: State) -> Option<String> {
        let includes = |values: &Option<String>, item| {
            values
                .as_ref()
                .is_none_or(|values| values.split(',').any(|value| value == item))
        };
        if !includes(&self.states, state.name()) {
            return None;
        }
        let kind = state
            .kind()
            .filter(|kind| includes(&self.kinds, kind))
            .map_or_else(String::new, |kind| format!(":kind={kind}"));
        Some(format!(
            "\x1b]7501;state={}:app={APP}{kind}\x1b\\",
            state.name()
        ))
    }
}

struct Tab {
    enabled: bool,
    noa: bool,
    state: State,
    title: String,
    last_title: String,
    last_report: Option<String>,
    noa_report: Option<String>,
    progress: Progress,
}

#[derive(Default)]
struct Progress {
    supported: bool,
    enabled: bool,
    working: bool,
    background: bool,
    visible: bool,
}

impl Progress {
    fn from_env(capable: bool, enabled: bool) -> Self {
        let program = std::env::var("TERM_PROGRAM").unwrap_or_default();
        let version = std::env::var("TERM_PROGRAM_VERSION").unwrap_or_default();
        let conemu = std::env::var("ConEmuANSI").is_ok_and(|value| value == "ON");
        Self {
            supported: capable
                && std::env::var_os("WT_SESSION").is_none()
                && supports_progress(&program, &version, conemu),
            enabled,
            ..Self::default()
        }
    }

    fn next_sequence(&mut self) -> Option<&'static str> {
        let visible = self.supported && self.enabled && (self.working || self.background);
        (std::mem::replace(&mut self.visible, visible) != visible).then_some(if visible {
            START_PROGRESS
        } else {
            CLEAR_PROGRESS
        })
    }

    fn update(&mut self) {
        if let Some(sequence) = self.next_sequence() {
            emit(sequence);
        }
    }

    fn hide(&mut self) {
        if std::mem::take(&mut self.visible) {
            emit(CLEAR_PROGRESS);
        }
    }
}

fn supports_progress(program: &str, version: &str, conemu_ansi: bool) -> bool {
    let required = match program {
        "ghostty" => (1, 2, 0),
        "iTerm.app" => (3, 6, 6),
        _ => return conemu_ansi,
    };
    let version = version.trim_start_matches('v');
    let mut parts = version
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.');
    let mut number = || parts.next().unwrap_or("0").parse::<u32>();
    let detected = (number(), number(), number());
    matches!(detected, (Ok(major), Ok(minor), Ok(patch)) if (major, minor, patch) >= required)
}

impl Tab {
    fn update(&mut self) {
        self.progress.update();
        if !self.enabled {
            return;
        }
        let capabilities = CAPABILITIES.get().filter(|_| !self.noa);
        let prefix = if self.noa || capabilities.is_some() {
            ""
        } else {
            self.state.glyph()
        };
        let title = format!("{prefix}{}", self.title);
        let mut output = String::new();
        if title != self.last_title {
            output.push_str(&format!("\x1b]2;{title}\x1b\\"));
            self.last_title = title;
        }
        if let Some(capabilities) = capabilities {
            let report = capabilities.report(self.state);
            if report != self.last_report {
                output.push_str(report.as_deref().unwrap_or(CLEAR_STATUS));
                self.last_report = report;
            }
        }
        emit(&output);
    }
}

fn emit(sequence: &str) {
    if !sequence.is_empty() {
        let mut output = io::stderr().lock();
        let _ = output
            .write_all(sequence.as_bytes())
            .and_then(|()| output.flush());
    }
}

pub struct TerminalTab {
    previous: Option<Tab>,
    attachment: bool,
}

impl TerminalTab {
    pub fn enter(title: bool, progress: bool) -> Self {
        Self::start(title, progress, false)
    }

    pub fn enter_attachment(title: bool, progress: bool) -> Self {
        Self::start(title, progress, true)
    }

    fn start(title: bool, progress: bool, attachment: bool) -> Self {
        let mut tab = TAB.lock().expect("terminal tab");
        let noa = crate::in_pane();
        let capable = noa || !std::env::var("TERM").is_ok_and(|term| term == "dumb");
        if let Some(parent) = tab.as_mut() {
            parent.progress.hide();
        }
        let mut session = Tab {
            enabled: title && capable && tab.as_ref().is_none_or(|previous| previous.enabled),
            noa,
            state: State::Idle,
            title: APP.to_owned(),
            last_title: String::new(),
            last_report: None,
            noa_report: None,
            progress: Progress::from_env(capable, progress),
        };
        if session.enabled {
            emit("\x1b[22;2t");
            session.update();
        }
        Self {
            previous: tab.replace(session),
            attachment,
        }
    }

    pub fn needs_probe(&self) -> bool {
        TAB.lock()
            .expect("terminal tab")
            .as_ref()
            .is_some_and(|tab| tab.enabled && !tab.noa && CAPABILITIES.get().is_none())
    }

    pub fn supported(fields: &str) {
        CAPABILITIES.get_or_init(|| Capabilities::parse(fields));
        if let Some(tab) = TAB.lock().expect("terminal tab").as_mut()
            && tab.enabled
            && !tab.noa
        {
            tab.update();
        }
    }

    pub fn set_title(title: Option<&str>) {
        if let Some(tab) = TAB.lock().expect("terminal tab").as_mut()
            && tab.enabled
        {
            tab.title = title
                .and_then(|title| title.lines().find(|line| !line.trim().is_empty()))
                .map(|line| {
                    line.trim()
                        .chars()
                        .filter(|ch| !ch.is_control())
                        .take(80)
                        .collect()
                })
                .filter(|title: &String| !title.is_empty())
                .unwrap_or_else(|| APP.to_owned());
            tab.update();
        }
    }

    pub fn acknowledge_result() {
        if let Some(tab) = TAB.lock().expect("terminal tab").as_mut()
            && tab.enabled
            && !tab.noa
            && tab.state.finished()
        {
            tab.state = State::Idle;
            tab.update();
        }
    }

    pub fn set_progress_enabled(enabled: bool) {
        if let Some(tab) = TAB.lock().expect("terminal tab").as_mut() {
            tab.progress.enabled = enabled;
            tab.progress.update();
        }
    }

    pub fn set_background_progress(active: bool) {
        if let Some(tab) = TAB.lock().expect("terminal tab").as_mut() {
            tab.progress.background = active;
            tab.progress.update();
        }
    }

    pub fn set_working_progress(active: bool) {
        if let Some(tab) = TAB.lock().expect("terminal tab").as_mut() {
            tab.progress.working = active;
            tab.progress.update();
        }
    }

    pub(super) fn report(
        state: AgentState<'_>,
        noa_frame: Option<&str>,
        background: Option<bool>,
    ) -> bool {
        let mut tab = TAB.lock().expect("terminal tab");
        let Some(tab) = tab.as_mut() else {
            return true;
        };
        tab.progress.working = matches!(state, AgentState::Working(_));
        if let Some(active) = background {
            tab.progress.background = active;
        }
        if !tab.enabled {
            tab.progress.update();
            return false;
        }
        tab.state = match state {
            AgentState::Idle if !tab.noa && tab.state.finished() => tab.state,
            AgentState::Idle => State::Idle,
            AgentState::Working(_) => State::Working,
            AgentState::Permission(_) => State::Permission,
            AgentState::Question(_) => State::Question,
            AgentState::Done(_) => State::Done,
            AgentState::Error(_) => State::Error,
        };
        tab.update();
        tab.noa_report = noa_frame.map(str::to_owned);
        tab.noa
    }
}

impl Drop for TerminalTab {
    fn drop(&mut self) {
        let mut current = TAB.lock().expect("terminal tab");
        let previous = self.previous.take();
        let Some(mut tab) = std::mem::replace(&mut *current, previous) else {
            return;
        };
        tab.progress.hide();
        if tab.enabled {
            emit("\x1b[23;2t");
            if self.attachment && (tab.noa_report.is_some() || tab.last_report.is_some()) {
                emit(CLEAR_STATUS);
            }
        }
        if self.attachment
            && let Some(parent) = current.as_mut()
        {
            if tab.enabled {
                parent.last_report = None;
                parent.update();
                if let Some(frame) = &parent.noa_report {
                    emit(frame);
                }
            } else {
                parent.progress.update();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_dispatched_only_to_recognized_ansi_terminals() {
        assert!(supports_progress("ghostty", "1.2.0", false));
        assert!(supports_progress("ghostty", "v1.3.0+release", false));
        assert!(!supports_progress("ghostty", "1.1.99", false));
        assert!(!supports_progress("ghostty", "unknown", false));
        assert!(supports_progress("iTerm.app", "3.6.6", false));
        assert!(!supports_progress("iTerm.app", "3.6.5", false));
        assert!(!supports_progress("kitty", "99.0.0", false));
        assert!(supports_progress("", "", true));
        assert!(!supports_progress("", "", false));
    }

    #[test]
    fn progress_survives_the_foreground_turn_while_a_background_agent_is_running() {
        let mut progress = Progress {
            supported: true,
            enabled: true,
            ..Progress::default()
        };
        assert_eq!(progress.next_sequence(), None);
        progress.working = true;
        assert_eq!(progress.next_sequence(), Some(START_PROGRESS));
        progress.background = true;
        progress.working = false;
        assert_eq!(progress.next_sequence(), None);
        progress.enabled = false;
        assert_eq!(progress.next_sequence(), Some(CLEAR_PROGRESS));
        progress.enabled = true;
        assert_eq!(progress.next_sequence(), Some(START_PROGRESS));
        progress.background = false;
        assert_eq!(progress.next_sequence(), Some(CLEAR_PROGRESS));
        assert_eq!(progress.next_sequence(), None);
    }

    #[test]
    fn program_status_honors_advertised_states_and_blocked_kinds() {
        let defaults = Capabilities::parse("");
        assert_eq!(
            defaults.report(State::Question).as_deref(),
            Some("\x1b]7501;state=blocked:app=noa-code:kind=question\x1b\\")
        );
        let limited = Capabilities::parse("states=blocked,idle:kinds=question");
        assert_eq!(
            limited.report(State::Permission).as_deref(),
            Some("\x1b]7501;state=blocked:app=noa-code\x1b\\")
        );
        assert_eq!(limited.report(State::Working), None);
    }
}
