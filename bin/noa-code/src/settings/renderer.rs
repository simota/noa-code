use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::wall_clock::TimeFormat;

use super::global_config::external_editor_context;
use super::local::update_settings_file;
use super::preferences::{GlobalUiPreferences, PersonalTimeSettings};
use super::spinner_tips::VisibleTip;
use super::{SCROLL_SPEED, spinner_tips};

#[derive(Clone, Default)]
pub(crate) struct VerboseOutput {
    pub(super) enabled: bool,
    pub(super) personal: Option<Arc<RwLock<Option<bool>>>>,
}

impl VerboseOutput {
    pub(crate) fn enabled(&self) -> bool {
        self.personal
            .as_ref()
            .and_then(|value| *value.read().expect("verbose output preference"))
            .unwrap_or(self.enabled)
    }

    pub(crate) fn fixed(&self) -> bool {
        self.personal.is_none()
    }
}

#[derive(Default)]
pub(crate) struct FocusView {
    pub(super) enabled: bool,
    pub(super) config: Option<PathBuf>,
}

impl FocusView {
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }

    pub(crate) fn toggle(&mut self) -> io::Result<()> {
        self.enabled = !self.enabled;
        if let Some(config) = &self.config {
            let root = config.parent().expect("global configuration directory");
            update_settings_file(root, ".claude.json", |object| {
                object.insert("noaCodeFocusView".into(), Value::Bool(self.enabled));
                Ok(())
            })?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct TerminalRenderer {
    pub(super) fullscreen: bool,
    pub(super) classic_override: bool,
    pub(super) alternate_disabled: bool,
    pub(super) config: Option<PathBuf>,
    pub(super) auto_scroll: Option<bool>,
    pub(super) personal_auto_scroll: Option<Arc<RwLock<Option<bool>>>>,
    pub(super) global_ui: Arc<GlobalUiPreferences>,
    pub(super) external_editor_config: Option<PathBuf>,
    pub(crate) vim: VimPreferences,
    pub(crate) wheel: WheelPreferences,
    pub(super) spinner: Option<Box<SpinnerVerbs>>,
    pub(super) tips: Option<Box<spinner_tips::Rotation>>,
    pub(super) transcript: Box<TranscriptPreferences>,
    pub(super) respect_gitignore: Option<bool>,
}

#[derive(Default)]
pub(super) struct TranscriptPreferences {
    pub(super) max_prose_width: Option<usize>,
    pub(super) time_format: TimeFormat,
    pub(super) personal_time: Option<Arc<RwLock<PersonalTimeSettings>>>,
}

pub(super) struct SpinnerVerbs {
    pub(super) verbs: Vec<String>,
    pub(super) next: usize,
    pub(super) reduced_motion: bool,
    pub(super) personal_reduced_motion: Option<Arc<RwLock<Option<bool>>>>,
}

#[derive(Clone, Default)]
pub(crate) struct VimPreferences {
    pub(super) configured: bool,
    pub(super) personal: Option<Arc<RwLock<Option<bool>>>>,
    pub(crate) insert_remaps: Vec<[char; 2]>,
}

impl VimPreferences {
    pub(crate) fn enabled(&self) -> bool {
        self.personal
            .as_ref()
            .and_then(|value| *value.read().expect("editor mode preference"))
            .unwrap_or(self.configured)
    }
}

#[derive(Clone, Copy)]
enum WheelTerminal {
    Standard,
    Amplified,
    JetBrains,
}

#[derive(Clone, Copy, Default)]
pub(super) enum WheelOverride {
    #[default]
    Inherited,
    Selected(Option<f64>),
}

#[derive(Clone)]
pub(crate) struct WheelPreferences {
    config: Option<PathBuf>,
    speed: Option<f64>,
    selection: Arc<RwLock<WheelOverride>>,
    terminal: WheelTerminal,
    acceleration: bool,
}

impl Default for WheelPreferences {
    fn default() -> Self {
        Self::new(
            None,
            std::env::var(SCROLL_SPEED).ok().as_deref(),
            true,
            Default::default(),
        )
    }
}

impl WheelPreferences {
    pub(super) fn new(
        config: Option<PathBuf>,
        speed: Option<&str>,
        acceleration: bool,
        selection: Arc<RwLock<WheelOverride>>,
    ) -> Self {
        let terminal = if std::env::var("TERMINAL_EMULATOR").as_deref() == Ok("JetBrains-JediTerm")
        {
            WheelTerminal::JetBrains
        } else if matches!(
            std::env::var("TERM_PROGRAM").as_deref(),
            Ok("ghostty" | "vscode")
        ) {
            WheelTerminal::Amplified
        } else {
            WheelTerminal::Standard
        };
        let speed = speed
            .and_then(|value| value.trim().parse().ok())
            .filter(|&value| value > 0.0 && value <= 20.0);
        Self {
            config,
            speed,
            selection,
            terminal,
            acceleration,
        }
    }

    pub(crate) fn jetbrains(&self) -> bool {
        matches!(self.terminal, WheelTerminal::JetBrains)
    }

    pub(crate) fn fine_steps(&self) -> bool {
        matches!(self.terminal, WheelTerminal::Amplified)
    }

    pub(crate) fn default_speed(&self) -> f64 {
        match self.terminal {
            WheelTerminal::Standard => 3.0,
            WheelTerminal::Amplified | WheelTerminal::JetBrains => 1.0,
        }
    }

    pub(crate) fn configured_speed(&self) -> Option<f64> {
        match *self.selection.read().expect("wheel speed preference") {
            WheelOverride::Inherited => self.speed,
            WheelOverride::Selected(speed) => speed,
        }
    }

    pub(crate) fn lines(&self) -> f64 {
        if self.jetbrains() {
            self.default_speed()
        } else {
            self.configured_speed()
                .unwrap_or_else(|| self.default_speed())
        }
    }

    pub(crate) fn accelerates(&self) -> bool {
        self.acceleration && !self.jetbrains()
    }

    pub(crate) fn save(&self, speed: Option<f64>) -> io::Result<()> {
        if let Some(config) = &self.config {
            update_settings_file(config, "settings.json", |object| {
                if let Some(speed) = speed {
                    let env = object
                        .entry("env")
                        .or_insert_with(|| Value::Object(Map::new()));
                    let env = env.as_object_mut().ok_or_else(|| {
                        io::Error::other("Expected an env object in settings.json.")
                    })?;
                    env.insert(SCROLL_SPEED.into(), Value::String(speed.to_string()));
                } else if let Some(env) = object.get_mut("env").and_then(Value::as_object_mut) {
                    env.remove(SCROLL_SPEED);
                }
                Ok(())
            })?;
        }
        *self.selection.write().expect("wheel speed preference") = WheelOverride::Selected(speed);
        Ok(())
    }
}

impl TerminalRenderer {
    pub(crate) fn time_format(&self) -> TimeFormat {
        self.transcript
            .personal_time
            .as_ref()
            .and_then(|personal| {
                personal
                    .read()
                    .expect("personal time settings")
                    .format
                    .clone()
            })
            .unwrap_or_else(|| self.transcript.time_format.clone())
    }

    pub(crate) fn max_prose_width(&self) -> Option<usize> {
        self.transcript.max_prose_width
    }

    pub(crate) fn file_mentions_respect_gitignore(&self) -> bool {
        self.respect_gitignore
            .unwrap_or_else(|| !self.global_ui.show_gitignored_files.load(Ordering::Relaxed))
    }

    pub(crate) fn advance_working_tip(&mut self, elapsed: Duration) {
        if let Some(tips) = &mut self.tips {
            tips.advance(elapsed);
        }
    }

    pub(crate) fn working_tip(&self) -> Option<VisibleTip<'_>> {
        self.tips.as_ref()?.visible()
    }

    pub(crate) fn start_working_tips(&mut self) {
        if let Some(tips) = &mut self.tips {
            tips.start_turn();
        }
    }

    pub(crate) fn start_working_verb(&mut self) -> usize {
        let Some(spinner) = &mut self.spinner else {
            return 0;
        };
        let start = spinner.next;
        spinner.next = (start + 1) % spinner.verbs.len();
        start
    }

    pub(crate) fn working_verb(&self, start: usize, elapsed: Duration) -> &str {
        let Some(spinner) = &self.spinner else {
            return "Working";
        };
        if let [verb] = spinner.verbs.as_slice() {
            return verb;
        }
        let reduced_motion = spinner
            .personal_reduced_motion
            .as_ref()
            .and_then(|value| *value.read().expect("reduce motion preference"))
            .unwrap_or(spinner.reduced_motion);
        let advance = if reduced_motion {
            0
        } else {
            elapsed.as_secs() / 2
        };
        let advance = (advance % spinner.verbs.len() as u64) as usize;
        &spinner.verbs[(start + advance) % spinner.verbs.len()]
    }

    pub(crate) fn external_editor_context(&self) -> bool {
        external_editor_context(self.external_editor_config.as_deref())
    }

    pub(crate) fn copy_on_select(&self) -> bool {
        !self.global_ui.manual_selection_copy.load(Ordering::Relaxed)
    }

    pub(crate) fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    pub(crate) fn auto_scroll(&self) -> bool {
        self.personal_auto_scroll
            .as_ref()
            .and_then(|value| *value.read().expect("auto-scroll preference"))
            .or(self.auto_scroll)
            .unwrap_or(true)
    }

    pub(crate) fn focus_available(&self) -> bool {
        self.fullscreen || !self.classic_override
    }

    pub(crate) fn command(&mut self, argument: &str, focused: bool) -> String {
        let fullscreen = match argument {
            "" => return Self::status(self.fullscreen || focused),
            "default" | "classic" => false,
            "fullscreen" if self.alternate_disabled => {
                return "Alternate screen is disabled by CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN."
                    .to_owned();
            }
            "fullscreen" => true,
            _ => return "Use /tui [classic|fullscreen].".to_owned(),
        };
        if let Some(config) = &self.config
            && let Err(error) = update_settings_file(config, "settings.json", |object| {
                let setting = if fullscreen { "fullscreen" } else { "default" };
                object.insert("tui".into(), Value::String(setting.into()));
                Ok(())
            })
        {
            return format!("Cannot save terminal renderer: {error}");
        }
        self.fullscreen = fullscreen;
        self.classic_override = !fullscreen;
        Self::status(fullscreen)
    }

    pub(crate) fn classic_command(argument: &str) -> &'static str {
        match argument {
            "" | "default" | "classic" => "Terminal renderer: classic",
            "fullscreen" => {
                "Fullscreen rendering requires an interactive terminal with the rich interface."
            }
            _ => "Use /tui [classic|fullscreen].",
        }
    }

    fn status(fullscreen: bool) -> String {
        if fullscreen {
            "Terminal renderer: fullscreen"
        } else {
            "Terminal renderer: classic"
        }
        .to_owned()
    }
}
