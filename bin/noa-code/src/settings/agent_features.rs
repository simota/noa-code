use std::borrow::Cow;
use std::io;
use std::path::{Path, PathBuf};

use noa_code_anthropic::WebFetchTiming;
use serde_json::Value;

use super::environment::enabled_switch;
use super::local::update_settings_file;
use super::model_catalog::model_uses_simple_system_prompt;
use super::{
    DISABLE_AGENT_VIEW, DISABLE_AGENT_VIEW_ENV, DISABLE_BACKGROUND_TASKS, DISABLE_BUNDLED_SKILLS,
    DISABLE_CRON, DISABLE_INSTALLATION_CHECKS_ENV, DISABLE_WEB_FETCH, EXPERIMENTAL_AGENT_TEAMS,
    FORK_SUBAGENT, LOOP_KEEPALIVE, MAX_TURNS_ENV, NEW_INIT_ENV, SIMPLE_SYSTEM_PROMPT_ENV,
    SUBAGENT_DEPTH, Settings, WEB_FETCH_CACHE_TTL_MS, WEB_FETCH_DEADLINE_MS, WEB_FETCH_SILENCE_MS,
};

pub(super) fn positive_depth(value: &str) -> Option<usize> {
    value.parse().ok().filter(|&depth| depth > 0)
}

impl Settings {
    pub fn agent(&self) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("agent").and_then(Value::as_str))
    }

    pub fn output_style(&self) -> Option<&str> {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("outputStyle").and_then(Value::as_str))
    }

    pub(crate) fn notification_preference(&self) -> (Cow<'_, str>, bool) {
        let configured = self.configured_notification_channel();
        if let Some((index, value)) = configured
            && Some(index) != self.personal_layer
        {
            return (Cow::Borrowed(value), true);
        }
        let personal = self
            .personal_notification_channel
            .read()
            .expect("notification preference");
        let previous = configured
            .map(|(_, value)| value)
            .or(self.legacy_notification_channel.as_deref())
            .unwrap_or("auto");
        (
            personal.clone().map_or(Cow::Borrowed(previous), Cow::Owned),
            false,
        )
    }

    pub(super) fn configured_notification_channel(&self) -> Option<(usize, &str)> {
        self.layers
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, layer)| Some((index, layer.get("preferredNotifChannel")?.as_str()?)))
    }

    pub(crate) fn save_notification_preference(&self, user: &Path, value: &str) -> io::Result<()> {
        update_settings_file(user, "settings.json", |object| {
            object.insert("preferredNotifChannel".into(), Value::from(value));
            Ok(())
        })?;
        *self
            .personal_notification_channel
            .write()
            .expect("notification preference") = Some(value.to_owned());
        Ok(())
    }

    pub fn subagent_depth(&self) -> usize {
        std::env::var(SUBAGENT_DEPTH)
            .ok()
            .as_deref()
            .and_then(positive_depth)
            .or(self.subagent_depth)
            .unwrap_or(3)
    }

    pub fn background_tasks_enabled(&self) -> bool {
        !self.mode.bare && self.model_environment(DISABLE_BACKGROUND_TASKS).as_deref() != Some("1")
    }

    pub(crate) fn model_forks_enabled(&self) -> bool {
        self.background_tasks_enabled()
            && !self.mode.safe
            && !self.mode.restricted
            && self
                .model_environment(FORK_SUBAGENT)
                .as_deref()
                .is_none_or(|value| {
                    !["0", "false", "off", "no"]
                        .iter()
                        .any(|disabled| value.trim().eq_ignore_ascii_case(disabled))
                })
    }

    pub(crate) fn left_arrow_opens_agents(&self) -> bool {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("leftArrowOpensAgents").and_then(Value::as_bool))
            .unwrap_or(true)
    }

    pub(crate) fn agent_view_enabled(&self) -> bool {
        !self.mode.bare
            && !self.mode.restricted
            && self.configured_environment(DISABLE_AGENT_VIEW_ENV) != Some("1")
            && !std::env::var_os(DISABLE_AGENT_VIEW_ENV).is_some_and(|value| value == "1")
            && !self
                .layers
                .iter()
                .rev()
                .find_map(|layer| layer.get(DISABLE_AGENT_VIEW)?.as_bool())
                .unwrap_or(false)
    }

    pub(crate) fn agent_teams_enabled(&self) -> bool {
        self.background_tasks_enabled()
            && self.model_environment(EXPERIMENTAL_AGENT_TEAMS).as_deref() == Some("1")
    }

    pub(crate) fn teammate_mode(&self) -> Result<crate::team_panes::Mode, String> {
        use clap::ValueEnum;
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("teammateMode"))
            .map_or(Ok(crate::team_panes::Mode::InProcess), |value| {
                value
                    .as_str()
                    .and_then(|value| crate::team_panes::Mode::from_str(value, false).ok())
                    .ok_or_else(|| "teammateMode must be in-process, auto, tmux, or iterm2".into())
            })
    }

    pub fn schedules_enabled(&self) -> bool {
        !self.mode.bare && self.model_environment(DISABLE_CRON).as_deref() != Some("1")
    }

    pub(crate) fn bare(&self) -> bool {
        self.mode.bare
    }

    pub(crate) fn safe_mode(&self) -> bool {
        self.mode.safe
    }

    pub fn web_fetch_enabled(&self) -> bool {
        self.model_environment(DISABLE_WEB_FETCH).as_deref() != Some("1")
    }

    pub fn web_fetch_timing(&self) -> WebFetchTiming {
        let milliseconds = |key| {
            self.model_environment(key)
                .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))?
                .parse()
                .ok()
        };
        WebFetchTiming {
            deadline_ms: milliseconds(WEB_FETCH_DEADLINE_MS),
            cache_ttl_ms: milliseconds(WEB_FETCH_CACHE_TTL_MS),
            silence_ms: milliseconds(WEB_FETCH_SILENCE_MS),
        }
    }

    pub(crate) fn web_search_limit(&self, interactive: bool) -> crate::web_tools::SearchLimit {
        let calls = |key| {
            self.model_environment(key)
                .filter(|value| {
                    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
                })
                .map(|value| value.parse().unwrap_or(u64::MAX))
        };
        crate::web_tools::SearchLimit::new(
            interactive,
            calls(crate::web_tools::SEARCH_CAP_ENV),
            calls(crate::web_tools::SEARCH_REFILL_ENV),
        )
    }

    pub fn bundled_loop_enabled(&self) -> bool {
        self.bundled_skills_enabled()
    }

    pub(crate) fn debug_skill_enabled(&self) -> bool {
        self.bundled_skills_enabled() && !self.skill_turned_off("debug")
    }

    pub(crate) fn debug_settings_paths(&self) -> Vec<PathBuf> {
        self.directories
            .config_files
            .loaded_paths()
            .chain(
                self.flag_settings
                    .as_ref()
                    .and_then(|layer| layer.path.clone()),
            )
            .filter(|path| self.permissions.permits_context_file(path))
            .collect()
    }

    fn bundled_skills_enabled(&self) -> bool {
        self.model_environment(DISABLE_BUNDLED_SKILLS).as_deref() != Some("1")
            && self
                .layers
                .iter()
                .rev()
                .find_map(|layer| layer.get("disableBundledSkills").and_then(Value::as_bool))
                != Some(true)
    }

    pub(crate) fn guided_init_enabled(&self) -> bool {
        self.model_environment(NEW_INIT_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn doctor_enabled(&self) -> bool {
        crate::doctor::enabled()
            && self.model_environment("DISABLE_DOCTOR_COMMAND").as_deref() != Some("1")
            && !self.skill_turned_off("doctor")
    }

    pub(crate) fn doctor_prompt_audit_enabled(&self) -> bool {
        self.doctor_enabled()
            && self.bundled_skills_enabled()
            && !self.skill_turned_off("claude-api")
    }

    fn skill_turned_off(&self, name: &str) -> bool {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| layer.get("skillOverrides")?.get(name)?.as_str())
            == Some("off")
    }

    pub fn loop_keepalive(&self) -> bool {
        self.model_environment(LOOP_KEEPALIVE).as_deref() == Some("1")
    }

    pub fn max_turns(&self) -> Result<Option<usize>, String> {
        let Some(raw) = self.model_environment(MAX_TURNS_ENV) else {
            return Ok(None);
        };
        let value = raw.trim();
        let parsed = noa_code_core::env::plain_number(value)
            .and_then(|turns| usize::try_from(turns).ok())
            .filter(|turns| *turns > 0);
        match parsed {
            Some(turns) => Ok(Some(turns)),
            None => Err(format!(
                "{MAX_TURNS_ENV} must be a positive integer, got {raw:?}"
            )),
        }
    }

    pub fn simple_system_prompt(&self, model: &str) -> bool {
        match self.model_environment(SIMPLE_SYSTEM_PROMPT_ENV) {
            Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                "1" => true,
                "0" | "false" | "no" | "off" => false,
                _ => model_uses_simple_system_prompt(model),
            },
            None => model_uses_simple_system_prompt(model),
        }
    }

    pub fn installation_checks_disabled(&self) -> bool {
        self.model_environment(DISABLE_INSTALLATION_CHECKS_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
    }
}
