use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::atomic::Ordering;

use serde_json::{Map, Value};

use crate::tui;

use super::environment::enabled_switch;
use super::layer_sources::is_true;
use super::local::update_settings_file;
use super::settings_files::{object, read_file};
use super::terminal_preferences::DiffTool;
use super::{
    AUTO_CONNECT_IDE, AUTO_CONNECT_IDE_ENV, AUTO_INSTALL_IDE_EXTENSION,
    BG_TASKS_REPORT_RUNNING_ENV, DEFAULT_TO_AGENTS_VIEW, DISABLE_AGENT_PROGRESS_SUMMARIES_ENV,
    DISABLE_BG_STABLE_PATH_ENV, DISABLE_EXPLORE_PLAN_AGENTS_ENV, DISABLE_PROMPT_CACHING,
    EMIT_SESSION_STATE_EVENTS_ENV, EXIT_AFTER_STOP_DELAY_ENV, EXTERNAL_EDITOR_CONTEXT,
    IDE_HOST_OVERRIDE_ENV, IDE_SKIP_AUTO_INSTALL_ENV, IDE_SKIP_VALID_CHECK_ENV,
    PR_STATUS_FOOTER_ENABLED, RESPECT_GITIGNORE, SHOW_TURN_DURATION,
    SKIP_DANGEROUS_MODE_PERMISSION_PROMPT, STARTUP_FAILURE_RESULTS_ENV, SUBAGENT_HISTORY_ENV,
    Settings, TERMINAL_PROGRESS_BAR, WORKER_CHECKIN_SCHEDULE_ENV, local, managed,
};

const AUTO_MODE_NOTICE_SHOWN: &str = "hasShownAutoModeNotice";

pub(crate) fn screen_reader_options(
    user: Option<&Path>,
    explicit: Option<&Map<String, Value>>,
    managed: &managed::PluginPolicy,
) -> tui::screen_reader::Options {
    let personal = user
        .and_then(|root| read_file(&crate::paths::user_settings_path(root), None).ok())
        .and_then(|bytes| object(&bytes));
    let (_, managed) = managed.configuration();
    let mut options = tui::screen_reader::Options::default();
    for layer in personal.iter().chain(explicit).chain(managed.iter()) {
        options.apply(layer);
    }
    options
}

pub(crate) fn default_to_agents_view(path: &Path) -> io::Result<bool> {
    let root = path.parent().expect("global configuration directory");
    let result = root.canonicalize().and_then(|root| {
        let path = root.join(".claude.json");
        local::read_object(&path, &root)
    });
    match result {
        Ok(config) => Ok(config.get(DEFAULT_TO_AGENTS_VIEW) == Some(&Value::Bool(true))),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn legacy_global_settings(path: &Path) -> Option<Map<String, Value>> {
    let root = path.parent()?.canonicalize().ok()?;
    local::read_object(&root.join(".claude.json"), &root).ok()
}

pub(super) fn external_editor_context(path: Option<&Path>) -> bool {
    path.and_then(legacy_global_settings)
        .is_some_and(|config| config.get(EXTERNAL_EDITOR_CONTEXT) == Some(&Value::Bool(true)))
}

pub(crate) fn save_default_to_agents_view(path: &Path, enabled: bool) -> io::Result<()> {
    let root = path.parent().expect("global configuration directory");
    update_settings_file(root, ".claude.json", |object| {
        object.insert(DEFAULT_TO_AGENTS_VIEW.into(), Value::Bool(enabled));
        Ok(())
    })
}

pub(crate) fn disable_bg_stable_path_from_disk(user: Option<&Path>, managed_dir: &Path) -> bool {
    let check_layer = |layer: &Map<String, Value>| {
        layer
            .get("env")
            .and_then(Value::as_object)
            .and_then(|env| env.get(DISABLE_BG_STABLE_PATH_ENV))
            .and_then(Value::as_str)
            .is_some_and(enabled_switch)
    };
    if let Some(user_dir) = user
        && let Ok(bytes) = read_file(&crate::paths::user_settings_path(user_dir), None)
        && let Ok(Value::Object(layer)) = serde_json::from_slice::<Value>(&bytes)
        && check_layer(&layer)
    {
        return true;
    }
    if let Ok(managed) = managed::PluginPolicy::read(managed_dir) {
        let (_, layers) = managed.configuration();
        return layers.iter().any(check_layer);
    }
    false
}

impl Settings {
    pub(crate) fn version_policy(&self) -> &crate::updates::VersionPolicy {
        &self.version_policy
    }

    pub(super) fn apply_global_ide_and_notice(&mut self, legacy: &Map<String, Value>) {
        self.auto_connect_ide = legacy.get(AUTO_CONNECT_IDE).and_then(Value::as_bool);
        self.auto_install_ide_extension = legacy
            .get(AUTO_INSTALL_IDE_EXTENSION)
            .and_then(Value::as_bool);
        self.auto_mode_notice_shown =
            legacy.get(AUTO_MODE_NOTICE_SHOWN).and_then(Value::as_bool) == Some(true);
        self.global_workflow_size_guideline = legacy
            .get(crate::workflows::SIZE_GUIDELINE)
            .and_then(Value::as_str)
            .and_then(crate::workflows::SizeGuideline::parse);
    }

    #[cfg(test)]
    pub(crate) fn isolate_peer_machines(&self) -> bool {
        self.isolate_peer_machines
    }

    pub(crate) fn needs_auto_mode_notice(&self) -> bool {
        !self.skip_auto_permission_prompt && !self.auto_mode_notice_shown
    }

    pub(crate) fn skip_dangerous_mode_permission_prompt(&self) -> bool {
        self.skip_dangerous_mode_permission_prompt
    }

    pub(crate) fn skip_dangerous_mode_permission_prompt_background(&self) -> bool {
        self.skip_dangerous_mode_permission_prompt_background
    }

    pub(crate) fn ide_host_override(&self) -> Option<String> {
        self.model_environment(IDE_HOST_OVERRIDE_ENV)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }

    pub(crate) fn ide_skip_valid_check(&self) -> bool {
        self.model_environment(IDE_SKIP_VALID_CHECK_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn auto_connect_ide(&self) -> bool {
        if let Some(value) = self.model_environment(AUTO_CONNECT_IDE_ENV)
            && let Some(override_flag) = noa_code_core::env::switch(&value)
        {
            return override_flag;
        }
        self.auto_connect_ide.unwrap_or(false)
    }

    pub(crate) fn auto_install_ide_extension(&self) -> bool {
        if self
            .model_environment(IDE_SKIP_AUTO_INSTALL_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
        {
            return false;
        }
        self.auto_install_ide_extension.unwrap_or(true)
    }

    pub(crate) fn emit_session_state_events(&self) -> bool {
        self.model_environment(EMIT_SESSION_STATE_EVENTS_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn startup_failure_results(&self) -> bool {
        self.model_environment(STARTUP_FAILURE_RESULTS_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn exit_after_stop_delay(&self) -> Option<std::time::Duration> {
        self.model_environment(EXIT_AFTER_STOP_DELAY_ENV)
            .as_deref()
            .and_then(noa_code_core::env::number)
            .map(std::time::Duration::from_millis)
    }

    pub(crate) fn bg_tasks_report_running(&self) -> bool {
        self.model_environment(BG_TASKS_REPORT_RUNNING_ENV)
            .as_deref()
            .and_then(noa_code_core::env::switch)
            .unwrap_or(true)
    }

    #[cfg(test)]
    pub(super) fn disable_bg_stable_path(&self) -> bool {
        self.disable_bg_stable_path
    }

    pub(crate) fn agent_progress_summaries_disabled(&self) -> bool {
        self.model_environment(DISABLE_AGENT_PROGRESS_SUMMARIES_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn disable_explore_plan_agents(&self) -> bool {
        self.model_environment(DISABLE_EXPLORE_PLAN_AGENTS_ENV)
            .as_deref()
            .is_some_and(enabled_switch)
    }

    pub(crate) fn subagent_history_enabled(&self) -> bool {
        self.model_environment(SUBAGENT_HISTORY_ENV)
            .as_deref()
            .and_then(noa_code_core::env::switch)
            .unwrap_or(true)
    }

    pub(crate) fn worker_checkin_schedule(
        &self,
    ) -> Option<crate::background_tasks::WorkerCheckinSchedule> {
        if self
            .model_environment("CLAUDE_AUTO_BACKGROUND_TASKS")
            .as_deref()
            != Some("1")
        {
            return None;
        }
        let raw = self.model_environment(WORKER_CHECKIN_SCHEDULE_ENV)?;
        crate::background_tasks::WorkerCheckinSchedule::parse(&raw)
    }

    pub(crate) fn workflow_max_concurrent_agents(&self) -> usize {
        let cpus = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(16);
        crate::workflows::parse_max_concurrent_agents(
            self.model_environment(crate::workflows::MAX_CONCURRENT_AGENTS_ENV)
                .as_deref(),
            cpus,
        )
    }

    pub(crate) fn workflow_prefix_stagger(&self) -> std::time::Duration {
        let caching_disabled = self
            .model_environment(DISABLE_PROMPT_CACHING)
            .as_deref()
            .is_some_and(enabled_switch);
        crate::workflows::parse_prefix_stagger_ms(
            self.model_environment(crate::workflows::PREFIX_STAGGER_MS_ENV)
                .as_deref(),
            caching_disabled,
        )
    }

    pub(crate) fn workflow_keyword_trigger_enabled(&self) -> bool {
        self.layers
            .iter()
            .rev()
            .find_map(|layer| {
                layer
                    .get(crate::workflows::KEYWORD_TRIGGER_ENABLED)?
                    .as_bool()
            })
            .unwrap_or(true)
    }

    pub(crate) fn workflow_size_guideline(&self) -> (crate::workflows::SizeGuideline, bool) {
        if let Some(configured) = self.layers.iter().rev().find_map(|layer| {
            layer
                .get(crate::workflows::SIZE_GUIDELINE)?
                .as_str()
                .and_then(crate::workflows::SizeGuideline::parse)
        }) {
            return (configured, true);
        }
        (
            self.global_workflow_size_guideline.unwrap_or_default(),
            false,
        )
    }

    pub(crate) fn code_mode_request(&self) -> crate::code_mode::CodeModeRequest {
        crate::code_mode::resolve_request(
            &self.code_mode_sources,
            std::env::var(crate::code_mode::ENV).ok().as_deref(),
        )
    }

    pub(crate) fn code_mode_has_api_key_helper_or_custom_auth(&self) -> bool {
        if self.api_key_helper().is_some() {
            return true;
        }
        if self
            .model_environment("ANTHROPIC_AUTH_TOKEN")
            .is_some_and(|value| !value.trim().is_empty())
        {
            return true;
        }
        self.model_environment("ANTHROPIC_CUSTOM_HEADERS")
            .is_some_and(|raw| {
                raw.lines().any(|line| {
                    line.split_once(':').is_some_and(|(name, _)| {
                        let name = name.trim();
                        name.eq_ignore_ascii_case("authorization")
                            || name.eq_ignore_ascii_case("x-api-key")
                    })
                })
            })
    }

    pub(crate) fn mark_auto_mode_notice_shown(user_config: Option<&Path>) {
        let Some(path) = crate::mcp::global_config(user_config) else {
            return;
        };
        let (Some(dir), Some(file)) = (path.parent(), path.file_name().and_then(OsStr::to_str))
        else {
            return;
        };
        let _ = update_settings_file(dir, file, |object| {
            object.insert(AUTO_MODE_NOTICE_SHOWN.into(), Value::Bool(true));
            Ok(())
        });
    }

    pub(crate) fn save_skip_dangerous_mode_permission_prompt(user_config: Option<&Path>) {
        let Some(dir) = user_config else {
            return;
        };
        let _ = update_settings_file(dir, "settings.json", |object| {
            object.insert(
                SKIP_DANGEROUS_MODE_PERMISSION_PROMPT.into(),
                Value::Bool(true),
            );
            Ok(())
        });
    }

    pub(super) fn apply_legacy_global_settings(&mut self, user: Option<&Path>) {
        let has_notification = self.configured_notification_channel().is_some();
        let has_progress = self
            .configured_boolean_preference(TERMINAL_PROGRESS_BAR)
            .is_some();
        let has_verbose = self.configured_boolean_preference("verbose").is_some();
        self.focus_config = crate::mcp::global_config(user);
        self.renderer_config = user.map(Path::to_owned);
        let Some(legacy) = self
            .focus_config
            .as_deref()
            .and_then(legacy_global_settings)
        else {
            return;
        };
        if !has_notification {
            self.legacy_notification_channel = legacy
                .get("preferredNotifChannel")
                .and_then(Value::as_str)
                .map(str::to_owned);
        }
        if !has_progress {
            self.legacy_terminal_progress =
                legacy.get(TERMINAL_PROGRESS_BAR).and_then(Value::as_bool);
        }
        if !has_verbose {
            self.legacy_verbose = legacy.get("verbose").and_then(Value::as_bool);
        }
        self.legacy_focus = is_true(&legacy, "noaCodeFocusView");
        self.legacy_diff_tool = legacy
            .get(DiffTool::KEY)
            .and_then(Value::as_str)
            .and_then(DiffTool::parse);
        self.apply_global_ide_and_notice(&legacy);
        self.global_ui.manual_selection_copy.store(
            legacy.get("copyOnSelect").and_then(Value::as_bool) == Some(false),
            Ordering::Relaxed,
        );
        self.global_ui.show_gitignored_files.store(
            legacy.get(RESPECT_GITIGNORE).and_then(Value::as_bool) == Some(false),
            Ordering::Relaxed,
        );
        self.global_ui.hide_pr_status_footer.store(
            legacy
                .get(PR_STATUS_FOOTER_ENABLED)
                .and_then(Value::as_bool)
                == Some(false),
            Ordering::Relaxed,
        );
        if self
            .configured_boolean_preference(SHOW_TURN_DURATION)
            .is_none()
        {
            self.personal_time
                .write()
                .expect("personal time settings")
                .show_turn_duration = legacy.get(SHOW_TURN_DURATION).and_then(Value::as_bool);
        }
    }
}
