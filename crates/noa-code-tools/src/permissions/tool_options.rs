use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::PermissionRules;
use crate::hooks::ShellEnvironment;

pub fn parse_glob_timeout_seconds(value: &str) -> Option<std::time::Duration> {
    let seconds = value.trim().parse::<f64>().ok()?;
    (seconds.is_finite() && seconds > 0.0).then(|| std::time::Duration::from_secs_f64(seconds))
}

pub fn parse_bash_max_output_length(value: &str) -> Option<usize> {
    let parsed = value.trim().parse::<usize>().ok()?;
    (parsed > 0).then(|| parsed.min(150_000))
}

pub fn clamp_bash_output_max_chars(value: u64) -> Option<usize> {
    (value > 0).then(|| {
        usize::try_from(value)
            .unwrap_or(usize::MAX)
            .clamp(4_000, 128_000)
    })
}

pub fn parse_env_truthy(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

pub(crate) fn default_glob_timeout() -> std::time::Duration {
    let wsl =
        std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSL_INTEROP").is_some();
    std::time::Duration::from_secs(if wsl { 60 } else { 20 })
}

#[derive(Clone, Default)]
pub(super) struct ToolOptions {
    glob_hidden: Option<bool>,
    glob_timeout: Option<std::time::Duration>,
    use_builtin_ripgrep: Option<bool>,
    ripgrep_binary: Option<PathBuf>,
    bash_output_max_chars: Option<usize>,
    maintain_project_working_dir: Option<bool>,
    bash_shell: Option<Option<PathBuf>>,
    shell_snapshot: Option<crate::ShellSnapshot>,
    shell_head_start: Option<bool>,
    shell_prefix: Option<Option<String>>,
    subprocess_env_scrub: Option<bool>,
    bash_edit_diff_enabled: Option<bool>,
    script_caps: Arc<Mutex<crate::subprocess::ScriptCapTracker>>,
}

impl PermissionRules {
    pub fn shell_environment(&self) -> &ShellEnvironment {
        &self.shell_environment
    }

    pub fn set_perforce_mode(&mut self, enabled: bool) {
        self.perforce_mode = Some(enabled);
    }

    pub(crate) fn perforce_mode(&self) -> bool {
        self.perforce_mode.unwrap_or_else(|| {
            std::env::var_os("CLAUDE_CODE_PERFORCE_MODE").is_some_and(|value| value == "1")
        })
    }

    pub fn set_glob_hidden(&mut self, include_hidden: bool) {
        self.tool_options.glob_hidden = Some(include_hidden);
    }

    pub(crate) fn glob_hidden(&self) -> bool {
        self.tool_options
            .glob_hidden
            .unwrap_or_else(|| std::env::var("CLAUDE_CODE_GLOB_HIDDEN").as_deref() != Ok("false"))
    }

    pub fn set_glob_timeout(&mut self, timeout: std::time::Duration) {
        self.tool_options.glob_timeout = Some(timeout);
    }

    pub(crate) fn glob_timeout(&self) -> std::time::Duration {
        self.tool_options.glob_timeout.unwrap_or_else(|| {
            std::env::var("CLAUDE_CODE_GLOB_TIMEOUT_SECONDS")
                .ok()
                .and_then(|value| parse_glob_timeout_seconds(&value))
                .unwrap_or_else(default_glob_timeout)
        })
    }

    pub fn set_use_builtin_ripgrep(&mut self, builtin: bool) {
        self.tool_options.use_builtin_ripgrep = Some(builtin);
    }

    pub(crate) fn use_builtin_ripgrep(&self) -> bool {
        self.tool_options
            .use_builtin_ripgrep
            .unwrap_or_else(|| std::env::var("USE_BUILTIN_RIPGREP").as_deref() != Ok("0"))
    }

    #[cfg(test)]
    pub(crate) fn set_ripgrep_binary(&mut self, binary: PathBuf) {
        self.tool_options.ripgrep_binary = Some(binary);
    }

    pub(crate) fn ripgrep_binary(&self) -> PathBuf {
        self.tool_options
            .ripgrep_binary
            .clone()
            .unwrap_or_else(|| PathBuf::from("rg"))
    }

    pub fn set_bash_output_max_chars(&mut self, max_chars: usize) {
        self.tool_options.bash_output_max_chars = Some(max_chars);
    }

    pub fn bash_output_max_chars(&self) -> usize {
        self.tool_options.bash_output_max_chars.unwrap_or_else(|| {
            std::env::var("BASH_MAX_OUTPUT_LENGTH")
                .ok()
                .and_then(|value| parse_bash_max_output_length(&value))
                .unwrap_or(crate::BASH_MAX_OUTPUT_CHARS)
        })
    }

    pub fn set_maintain_project_working_dir(&mut self, enabled: bool) {
        self.tool_options.maintain_project_working_dir = Some(enabled);
    }

    pub(crate) fn maintain_project_working_dir(&self) -> bool {
        self.tool_options
            .maintain_project_working_dir
            .unwrap_or_else(|| {
                std::env::var("CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR")
                    .ok()
                    .is_some_and(|value| parse_env_truthy(&value))
            })
    }

    pub fn set_bash_shell(&mut self, shell: Option<PathBuf>) {
        self.tool_options.bash_shell = Some(shell);
    }

    pub(crate) fn bash_shell(&self) -> Option<PathBuf> {
        match &self.tool_options.bash_shell {
            Some(shell) => shell.clone(),
            None => std::env::var("CLAUDE_CODE_SHELL")
                .ok()
                .and_then(|value| crate::sandbox::resolve_shell_binary(&value)),
        }
    }

    pub fn set_shell_snapshot(&mut self, snapshot: Option<crate::ShellSnapshot>) {
        self.tool_options.shell_snapshot = snapshot;
    }

    pub fn shell_snapshot(&self) -> Option<&crate::ShellSnapshot> {
        self.tool_options.shell_snapshot.as_ref()
    }

    pub fn set_shell_head_start(&mut self, enabled: bool) {
        self.tool_options.shell_head_start = Some(enabled);
    }

    pub fn shell_head_start(&self) -> bool {
        self.tool_options.shell_head_start.unwrap_or_else(|| {
            std::env::var("CLAUDE_CODE_DISABLE_SHELL_HEAD_START").as_deref() != Ok("1")
        })
    }

    pub fn set_shell_prefix(&mut self, prefix: Option<String>) {
        self.tool_options.shell_prefix = Some(prefix.filter(|value| !value.trim().is_empty()));
    }

    pub(crate) fn shell_prefix(&self) -> Option<String> {
        match &self.tool_options.shell_prefix {
            Some(prefix) => prefix.clone(),
            None => crate::subprocess::effective_shell_prefix(),
        }
    }

    pub fn set_subprocess_env_scrub(&mut self, enabled: bool) {
        self.tool_options.subprocess_env_scrub = Some(enabled);
    }

    pub(crate) fn subprocess_env_scrub(&self) -> bool {
        self.tool_options
            .subprocess_env_scrub
            .unwrap_or_else(crate::subprocess::effective_subprocess_env_scrub)
    }

    pub fn set_bash_edit_diff_enabled(&mut self, enabled: bool) {
        self.tool_options.bash_edit_diff_enabled = Some(enabled);
    }

    pub(crate) fn bash_edit_diff_enabled(&self) -> bool {
        match std::env::var("CLAUDE_CODE_BASH_EDIT_DIFF").as_deref() {
            Ok("1") => return true,
            Ok("0") => return false,
            _ => {}
        }
        self.tool_options.bash_edit_diff_enabled.unwrap_or(false)
    }

    pub fn set_script_caps(&mut self, limits: BTreeMap<String, usize>) {
        self.tool_options
            .script_caps
            .lock()
            .expect("script caps")
            .set_limits(limits);
    }

    pub(crate) fn check_script_caps(&self, command: &str) -> Result<(), String> {
        self.tool_options
            .script_caps
            .lock()
            .expect("script caps")
            .check_and_record(command)
    }
}
