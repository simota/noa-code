use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::tui;
use crate::wall_clock::TimeFormat;

use super::agent_features::positive_depth;
use super::env_allowlist::retained_environment;
use super::terminal_preferences::DiffTool;
use super::{
    AUTO_COMPACT_ENABLED, AWAY_SUMMARY_ENABLED, BASH_EDIT_DIFF_ENABLED, BASH_OUTPUT_MAX_CHARS,
    CLAUDE_CODE_PROCESS_WRAPPER, COMPANY_ANNOUNCEMENTS, DEFAULT_SHELL, DISABLE_AGENT_VIEW,
    DISABLE_WORKFLOWS, EDITOR_MODE, EMOJI_COMPLETION_ENABLED, ENABLE_WORKFLOWS, FILE_CHECKPOINTING,
    IDLE_COMPACTION, ISOLATE_PEER_MACHINES, PROMPT_CACHE_TTL, PROMPT_SUGGESTION_ENABLED,
    QUESTION_TIMEOUT, REDUCED_MOTION, RESPECT_GITIGNORE, RESPOND_TO_BASH_COMMANDS,
    RESPONSE_LANGUAGE, SHOW_THINKING_SUMMARIES, SHOW_TIPS, SHOW_TURN_DURATION,
    SKIP_AUTO_PERMISSION_PROMPT, SKIP_DANGEROUS_MODE_PERMISSION_PROMPT, SPINNER_VERBS,
    SUBAGENT_CACHE_TTL, SUBAGENT_DEPTH, SWITCH_MODELS_ON_FLAG, SYNTAX_HIGHLIGHTING_DISABLED,
    Settings, TERMINAL_PROGRESS_BAR, TERMINAL_TITLE_FROM_RENAME, THINKING_ENABLED, TIME_ZONE,
    USE_AUTO_MODE_DURING_PLAN, VIM_INSERT_REMAPS, attribution, managed, model_environment,
    spinner_tips,
};

const PROCESS_WRAPPER: &str = "processWrapper";

impl Settings {
    pub(super) fn configure_setting_hooks(
        &mut self,
        layer: &Map<String, Value>,
        source_dir: &Path,
        repo_settings: bool,
        source: (&str, Option<&Path>),
    ) {
        let trusted = !repo_settings || self.trusted_workspace_hooks;
        if self.mode.bare || self.mode.safe {
            let hooks = Map::from_iter([
                (
                    "disableAllHooks".into(),
                    if self.mode.bare {
                        Value::Bool(true)
                    } else {
                        Value::Null
                    },
                ),
                (
                    "disableSkillShellExecution".into(),
                    layer
                        .get("disableSkillShellExecution")
                        .cloned()
                        .unwrap_or(Value::Null),
                ),
            ]);
            self.directories
                .configure_named_hooks(&hooks, trusted, source_dir, source);
        } else {
            self.directories
                .configure_named_hooks(layer, trusted, source_dir, source);
        }
    }

    pub(super) fn push(
        &mut self,
        cwd: &Path,
        source_dir: &Path,
        repo_settings: bool,
        mut layer: Map<String, Value>,
        source: &str,
    ) -> Result<(), String> {
        if source != "managed settings" {
            for key in ["availableModelsMatch", "deniedModels", "managedMcpServers"] {
                if layer.remove(key).is_some() {
                    eprintln!(
                        "noa-code: Ignoring {key} in {source}. It requires managed settings."
                    );
                }
            }
            if self.managed_plugins.mcp_allowlist_locked() {
                layer.remove("allowedMcpServers");
            }
        }
        if self.mode.bare && source != "--settings" {
            layer.remove("apiKeyHelper");
        }
        if layer.get(ISOLATE_PEER_MACHINES).and_then(Value::as_bool) == Some(true) {
            self.isolate_peer_machines = true;
        }
        if repo_settings {
            layer.remove(crate::custom_headers_helper::SETTING);
            self.project_screen_reader_requested |=
                tui::screen_reader::requested_in_project(&layer);
            layer.remove("modelPicker");
            layer.remove("autoMode");
        }
        if self.managed_plugins.locks(managed::Customization::Hooks) {
            layer.remove("hooks");
        }
        if layer.get("agent").is_some_and(Value::is_string) {
            self.agent_from_workspace = repo_settings;
        }
        for kind in ["allow", "ask", "deny"] {
            if source == "managed settings" || repo_settings && kind == "allow" {
                continue;
            }
            self.permission_rules_summary.extend(
                layer
                    .get("permissions")
                    .and_then(|permissions| permissions.get(kind))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|rule| format!("{source} · {kind} · {}", tui::safe_text(rule))),
            );
        }
        if !self.mode.safe {
            if source == "managed settings"
                && let Some(disabled) = layer.get("disableDirectMcpSkills").and_then(Value::as_bool)
            {
                self.mcp.skills_disabled = disabled;
            }
            if self.mode.bare {
                self.mcp.add_admission(&layer, !repo_settings);
            } else {
                self.mcp.add(&layer, !repo_settings);
            }
        }
        if let Some(depth) = layer
            .get("env")
            .and_then(|env| env.get(SUBAGENT_DEPTH))
            .and_then(Value::as_str)
            .and_then(positive_depth)
        {
            self.subagent_depth = Some(depth);
        }
        if !repo_settings {
            self.record_process_wrapper(&layer, source);
        }
        if !repo_settings
            && let Some(value) = layer
                .get("env")
                .and_then(|env| env.get("CLAUDE_CODE_ADDITIONAL_DIRECTORIES_CLAUDE_MD"))
                .and_then(Value::as_str)
        {
            self.additional_instructions = value == "1";
        }
        let rules = Arc::get_mut(&mut self.permissions)
            .expect("settings are assembled before sharing their permissions");
        let mut launch = Map::new();
        if let Some(value) = layer.get("disableAutoMode") {
            launch.insert("disableAutoMode".into(), value.clone());
        }
        if let Some(permissions) = layer.get("permissions").and_then(Value::as_object) {
            let mut permissions = permissions.clone();
            for key in ["allow", "ask", "deny", "additionalDirectories"] {
                permissions.remove(key);
            }
            launch.insert("permissions".into(), Value::Object(permissions));
        }
        rules
            .add_settings(cwd, source_dir, repo_settings, &launch)
            .map_err(|error| format!("{source}: {error}"))?;
        self.record_telemetry(&layer, source, repo_settings);
        if let Some(env) = layer.get_mut("env").and_then(Value::as_object_mut) {
            if !repo_settings {
                self.monitor_network_environment
                    .extend(env.iter().filter_map(|(key, value)| {
                        if !matches!(
                            key.as_str(),
                            "https_proxy"
                                | "HTTPS_PROXY"
                                | "http_proxy"
                                | "HTTP_PROXY"
                                | "no_proxy"
                                | "NO_PROXY"
                                | "CLAUDE_CODE_PROXY_RESOLVES_HOSTS"
                        ) {
                            return None;
                        }
                        Some((key.clone(), value.as_str()?.to_owned()))
                    }));
            }
            env.retain(|key, value| retained_environment(key, value, repo_settings));
        }
        layer.retain(|key, value| retained_setting(key, value, repo_settings));
        self.layers.push(layer);
        Ok(())
    }

    fn record_process_wrapper(&mut self, layer: &Map<String, Value>, source: &str) {
        let env_wrapper = layer
            .get("env")
            .and_then(|env| env.get(CLAUDE_CODE_PROCESS_WRAPPER))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty());
        let key_wrapper = layer
            .get(PROCESS_WRAPPER)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty());
        if let Some(wrapper) = env_wrapper.or(key_wrapper) {
            let slot = self
                .process_wrapper
                .get_or_insert_with(|| Box::new((None, None)));
            if source == "managed settings" {
                slot.1 = Some(wrapper.to_owned());
            } else {
                slot.0 = Some(wrapper.to_owned());
            }
        }
    }
}

fn retained_setting(key: &str, value: &Value, repo_settings: bool) -> bool {
    if key == BASH_EDIT_DIFF_ENABLED {
        return !repo_settings || value == &Value::Bool(false);
    }
    if key == PROCESS_WRAPPER {
        return !repo_settings;
    }
    key == tui::spellcheck::KEY && !repo_settings
        || matches!(
            key,
            "model"
                | "advisorModel"
                | "agent"
                | "outputStyle"
                | "theme"
                | THINKING_ENABLED
                | SHOW_THINKING_SUMMARIES
                | USE_AUTO_MODE_DURING_PLAN
                | AUTO_COMPACT_ENABLED
                | "autoMemoryEnabled"
                | "autoMemoryDirectory"
                | IDLE_COMPACTION
                | PROMPT_CACHE_TTL
                | SUBAGENT_CACHE_TTL
                | "autoCompactWindow"
                | "effortLevel"
                | "ultracode"
                | DISABLE_WORKFLOWS
                | ENABLE_WORKFLOWS
                | "disableBundledSkills"
                | "modelSettings"
                | "modelOverrides"
                | "maxEffortLevel"
                | "fallbackModel"
                | SWITCH_MODELS_ON_FLAG
                | "availableModels"
                | "availableModelsMatch"
                | "deniedModels"
                | "enforceAvailableModels"
                | "modelPicker"
                | "apiKeyHelper"
                | crate::custom_headers_helper::SETTING
                | crate::telemetry::config::OTEL_HEADERS_HELPER_SETTING
                | model_environment::GCP_AUTH_REFRESH
                | model_environment::AWS_AUTH_REFRESH
                | model_environment::AWS_CREDENTIAL_EXPORT
                | "showClearContextOnPlanAccept"
                | "cleanupPeriodDays"
                | FILE_CHECKPOINTING
                | RESPOND_TO_BASH_COMMANDS
                | BASH_OUTPUT_MAX_CHARS
                | BASH_EDIT_DIFF_ENABLED
                | DEFAULT_SHELL
                | PROCESS_WRAPPER
                | RESPONSE_LANGUAGE
                | COMPANY_ANNOUNCEMENTS
                | "plansDirectory"
                | "includeGitInstructions"
                | attribution::KEY
                | attribution::LEGACY_KEY
                | "prUrlTemplate"
                | RESPECT_GITIGNORE
                | SHOW_TURN_DURATION
                | TimeFormat::KEY
                | TIME_ZONE
                | SYNTAX_HIGHLIGHTING_DISABLED
                | EMOJI_COMPLETION_ENABLED
                | "leftArrowOpensAgents"
                | "preferredNotifChannel"
                | TERMINAL_TITLE_FROM_RENAME
                | TERMINAL_PROGRESS_BAR
                | REDUCED_MOTION
                | SHOW_TIPS
                | spinner_tips::KEY
                | SPINNER_VERBS
                | "maxProseWidth"
                | tui::footer_links::KEY
                | "verbose"
                | "viewMode"
                | "tui"
                | DiffTool::KEY
                | EDITOR_MODE
                | VIM_INSERT_REMAPS
                | "autoScrollEnabled"
                | "wheelScrollAccelerationEnabled"
                | crate::updates::REQUIRED_MINIMUM_VERSION
                | crate::updates::REQUIRED_MAXIMUM_VERSION
                | ISOLATE_PEER_MACHINES
                | SKIP_AUTO_PERMISSION_PROMPT
                | SKIP_DANGEROUS_MODE_PERMISSION_PROMPT
                | crate::workflows::KEYWORD_TRIGGER_ENABLED
                | crate::workflows::SIZE_GUIDELINE
                | AWAY_SUMMARY_ENABLED
                | PROMPT_SUGGESTION_ENABLED
                | QUESTION_TIMEOUT
                | "teammateMode"
                | DISABLE_AGENT_VIEW
                | "claudeMdExcludes"
                | "worktree"
                | "env"
                | "autoMode"
                | "skillOverrides"
                | "skillListingBudgetFraction"
                | "skillListingMaxDescChars"
                | crate::mods::PREPEND_PLUGINS
                | crate::mods::APPEND_PLUGINS
        )
}
