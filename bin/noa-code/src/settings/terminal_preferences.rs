use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

use serde_json::Value;

use crate::tui;

use super::global_config::external_editor_context;
use super::local::update_settings_file;
use super::renderer::{
    SpinnerVerbs, TerminalRenderer, TranscriptPreferences, VimPreferences, WheelPreferences,
};
use super::{
    EDITOR_MODE, EXTERNAL_EDITOR_CONTEXT, SCROLL_SPEED, SPINNER_VERBS, Settings, VIM_INSERT_REMAPS,
    spinner_tips,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DiffTool {
    #[default]
    Auto,
    Terminal,
}

impl DiffTool {
    pub(crate) const KEY: &str = "diffTool";
    pub(crate) const CHOICES: [Self; 2] = [Self::Auto, Self::Terminal];

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::CHOICES
            .into_iter()
            .find(|choice| choice.value().eq_ignore_ascii_case(value))
    }

    pub(crate) fn value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Terminal => "terminal",
        }
    }
}

impl Settings {
    pub(super) fn configured_boolean_preference(&self, key: &str) -> Option<(bool, bool)> {
        self.layers
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, layer)| {
                let enabled = layer.get(key)?.as_bool()?;
                Some((enabled, self.personal_layer != Some(index)))
            })
    }

    pub(super) fn boolean_preference(&self, key: &str) -> (bool, bool) {
        self.configured_boolean_preference(key)
            .unwrap_or((true, false))
    }

    pub(super) fn view_mode(&self) -> Option<&str> {
        self.layers.iter().rev().find_map(|layer| {
            let mode = layer.get("viewMode")?.as_str()?;
            matches!(mode, "default" | "verbose" | "focus").then_some(mode)
        })
    }

    pub(crate) fn diff_tool(&self) -> (DiffTool, bool) {
        let configured = self
            .layers
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, layer)| {
                Some((index, DiffTool::parse(layer.get(DiffTool::KEY)?.as_str()?)?))
            });
        if let Some((index, value)) = configured
            && Some(index) != self.personal_layer
        {
            return (value, true);
        }
        let personal = *self
            .personal_diff_tool
            .read()
            .expect("diff tool preference");
        (
            personal
                .or(configured.map(|(_, value)| value))
                .or(self.legacy_diff_tool)
                .unwrap_or_default(),
            false,
        )
    }

    pub(crate) fn save_diff_tool(&self, user: &Path, tool: DiffTool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(DiffTool::KEY.into(), Value::from(tool.value()));
            Ok(())
        })?;
        *self
            .personal_diff_tool
            .write()
            .expect("diff tool preference") = Some(tool);
        Ok(())
    }

    pub(crate) fn terminal_renderer(&self) -> TerminalRenderer {
        let preference =
            self.layers
                .iter()
                .rev()
                .find_map(|layer| match layer.get("tui")?.as_str()? {
                    "default" => Some(false),
                    "fullscreen" => Some(true),
                    _ => None,
                });
        let alternate_disabled =
            std::env::var("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN").as_deref() == Ok("1");
        let fullscreen = if alternate_disabled {
            Some(false)
        } else {
            match std::env::var("CLAUDE_CODE_NO_FLICKER").as_deref() {
                Ok("0") => Some(false),
                Ok("1") => Some(true),
                _ => preference,
            }
        };
        let (auto_scroll, fixed) = self.boolean_preference("autoScrollEnabled");
        let (time_format, time_format_fixed) = self.time_format_preference();
        TerminalRenderer {
            fullscreen: fullscreen == Some(true),
            classic_override: fullscreen == Some(false),
            alternate_disabled,
            config: self.renderer_config.clone(),
            auto_scroll: Some(auto_scroll),
            personal_auto_scroll: (!fixed).then(|| self.personal_auto_scroll.clone()),
            global_ui: self.global_ui.clone(),
            external_editor_config: self.focus_config.clone(),
            vim: self.vim_preferences(),
            wheel: self.wheel_preferences(),
            spinner: self.spinner_verbs().map(Box::new),
            tips: None,
            transcript: Box::new(TranscriptPreferences {
                max_prose_width: self.max_prose_width(),
                time_format,
                personal_time: (!time_format_fixed).then(|| self.personal_time.clone()),
            }),
            respect_gitignore: self.configured_respect_gitignore(),
        }
    }

    pub(crate) fn max_prose_width(&self) -> Option<usize> {
        self.layers.iter().rev().find_map(|layer| {
            let width = layer.get("maxProseWidth")?.as_f64()?;
            (width >= 40.0 && width.fract() == 0.0).then_some(width as usize)
        })
    }

    pub(crate) fn footer_links(&self) -> Option<tui::footer_links::Shared> {
        let entries = self.layers.iter().enumerate().filter_map(|(index, layer)| {
            if self.workspace_model_layers.contains(&index) {
                return None;
            }
            layer.get(tui::footer_links::KEY)?.as_array()
        });
        tui::footer_links::Shared::new(entries.flatten())
    }

    pub(crate) fn interactive_renderer(
        &self,
        diagnostics: Option<&crate::model_diagnostics::ModelDiagnostics>,
        slash_commands: bool,
    ) -> TerminalRenderer {
        crate::wall_clock::zone::activate(self.time_zone());
        tui::terminal_options::install(self.terminal_options());
        if let Some(config) = self.spellcheck() {
            tui::spellcheck::start(config);
        }
        let mut renderer = self.terminal_renderer();
        let catalog = self.spinner_tips.get_or_init(|| {
            spinner_tips::Catalog::load(&self.layers, &self.workspace_model_layers)
        });
        catalog.log_warnings(diagnostics);
        let (enabled, fixed) = self.show_tips_preference();
        let (reduced_motion, motion_fixed) = self.reduced_motion_preference();
        renderer.tips = Some(Box::new(spinner_tips::Rotation::new(
            catalog,
            (enabled, (!fixed).then(|| self.personal_show_tips.clone())),
            (
                reduced_motion,
                (!motion_fixed).then(|| self.personal_reduced_motion.clone()),
            ),
            slash_commands,
            crate::managed_sessions::state_directory().ok(),
        )));
        renderer
    }

    fn spinner_verbs(&self) -> Option<SpinnerVerbs> {
        let (append, configured) = self.layers.iter().rev().find_map(|layer| {
            let config = layer.get(SPINNER_VERBS)?;
            let append = match config.get("mode")?.as_str()? {
                "append" => true,
                "replace" => false,
                _ => return None,
            };
            Some((append, config.get("verbs")?.as_array()?))
        })?;
        let verbs = configured
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|verb| !verb.is_empty() && !verb.chars().any(char::is_control))
            .map(str::to_owned);
        let verbs: Vec<_> = append
            .then(|| "Working".to_owned())
            .into_iter()
            .chain(verbs)
            .collect();
        let (reduced_motion, fixed) = self.reduced_motion_preference();
        (!verbs.is_empty()).then(|| SpinnerVerbs {
            verbs,
            next: 0,
            reduced_motion,
            personal_reduced_motion: (!fixed).then(|| self.personal_reduced_motion.clone()),
        })
    }

    pub(crate) fn wheel_preferences(&self) -> WheelPreferences {
        WheelPreferences::new(
            self.renderer_config.clone(),
            self.model_environment(SCROLL_SPEED).as_deref(),
            self.boolean_preference("wheelScrollAccelerationEnabled").0,
            self.wheel_override.clone(),
        )
    }

    pub(crate) fn copy_on_select(&self) -> bool {
        !self.global_ui.manual_selection_copy.load(Ordering::Relaxed)
    }

    pub(crate) fn external_editor_context(&self) -> bool {
        external_editor_context(self.focus_config.as_deref())
    }

    pub(crate) fn vim_preference(&self) -> (bool, bool) {
        let (configured, fixed) = self
            .layers
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, layer)| {
                let enabled = match layer.get(EDITOR_MODE)?.as_str()? {
                    "vim" => true,
                    "normal" => false,
                    _ => return None,
                };
                Some((enabled, self.personal_layer != Some(index)))
            })
            .unwrap_or_default();
        if fixed {
            return (configured, true);
        }
        let personal = self.personal_vim.read().expect("editor mode preference");
        (personal.unwrap_or(configured), false)
    }

    pub(crate) fn vim_preferences(&self) -> VimPreferences {
        let (configured, fixed) = self.vim_preference();
        let mut insert_remaps: Vec<_> = self
            .layers
            .iter()
            .filter_map(|layer| layer.get(VIM_INSERT_REMAPS)?.as_object())
            .flat_map(|remaps| remaps.iter())
            .filter_map(|(sequence, target)| {
                let mut chars = sequence.chars();
                let pair = [chars.next()?, chars.next()?];
                (target.as_str() == Some("<Esc>")
                    && chars.next().is_none()
                    && !pair.iter().any(|ch| ch.is_control()))
                .then_some(pair)
            })
            .collect();
        insert_remaps.sort_unstable();
        insert_remaps.dedup();
        VimPreferences {
            configured,
            personal: (!fixed).then(|| self.personal_vim.clone()),
            insert_remaps,
        }
    }

    pub(crate) fn save_vim_preference(&self, user: &Path, enabled: bool) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert(
                EDITOR_MODE.into(),
                Value::from(if enabled { "vim" } else { "normal" }),
            );
            Ok(())
        })?;
        *self.personal_vim.write().expect("editor mode preference") = Some(enabled);
        Ok(())
    }

    pub(crate) fn save_external_editor_context(&self, enabled: bool) -> io::Result<()> {
        let path = self
            .focus_config
            .as_deref()
            .ok_or_else(|| io::Error::other("Global config is unavailable in this session."))?;
        let root = path.parent().expect("global configuration directory");
        update_settings_file(root, ".claude.json", |object| {
            object.insert(EXTERNAL_EDITOR_CONTEXT.into(), Value::Bool(enabled));
            Ok(())
        })
    }

    pub(crate) fn save_copy_on_select(&self, enabled: bool) -> io::Result<()> {
        self.save_global_boolean("copyOnSelect", enabled)?;
        self.global_ui
            .manual_selection_copy
            .store(!enabled, Ordering::Relaxed);
        Ok(())
    }
}
