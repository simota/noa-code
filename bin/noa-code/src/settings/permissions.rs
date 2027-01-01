use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_tools::hooks::SHELL_ENV_FILE;
use noa_code_tools::{ClaudePermissionMode, PermissionMode, PermissionRules};

use crate::tui;

use super::{
    CLAUDE_CODE_SCRIPT_CAPS, CLAUDE_CODE_SHELL, CLAUDE_CODE_SHELL_PREFIX,
    CLAUDE_CODE_SUBPROCESS_ENV_SCRUB, CLAUDE_CODE_TMPDIR, CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE,
    CLAUDE_CODE_TOOL_MEMORY_LIMIT, DISABLE_SHELL_HEAD_START, GLOB_HIDDEN, GLOB_TIMEOUT_SECONDS,
    MAINTAIN_PROJECT_WORKING_DIR, PERFORCE_MODE, Settings, USE_BUILTIN_RIPGREP,
};

impl Settings {
    pub fn add_directories<'a>(
        &self,
        cwd: &Path,
        paths: impl IntoIterator<Item = &'a Path>,
        warn: bool,
    ) -> Vec<(PathBuf, PathBuf)> {
        let mut added = Vec::new();
        for path in paths {
            match self.permissions.add_directory(cwd, path) {
                Ok(directory) if directory != cwd => added.push((path.to_owned(), directory)),
                Ok(_) => {}
                Err(error) if warn => eprintln!(
                    "noa-code: cannot add directory {}: {error}",
                    tui::safe_text(&path.to_string_lossy())
                ),
                Err(_) => {}
            }
        }
        added
    }

    pub fn configure_permissions(
        &mut self,
        cwd: &Path,
        cli_mode: Option<ClaudePermissionMode>,
        native: Option<PermissionMode>,
        saved: Option<&str>,
        grants: &[String],
    ) -> Result<(PermissionMode, &'static str), String> {
        self.configure_tool_environment();
        let rules = Arc::get_mut(&mut self.permissions)
            .expect("launch permissions are configured before sharing");
        add_cli_grants(rules, &mut self.permission_rules_summary, cwd, grants)?;
        resolve_permission_mode(rules, cli_mode, native, saved, self.mode.restricted)
    }

    fn configure_tool_environment(&mut self) {
        let perforce_mode = self
            .configured_environment(PERFORCE_MODE)
            .map(|value| value == "1");
        let glob_hidden = self
            .configured_environment(GLOB_HIDDEN)
            .map(|value| value != "false");
        let glob_timeout = self
            .configured_environment(GLOB_TIMEOUT_SECONDS)
            .and_then(noa_code_tools::parse_glob_timeout_seconds);
        let use_builtin_ripgrep = self
            .configured_environment(USE_BUILTIN_RIPGREP)
            .map(|value| value != "0");
        let bash_output_max_chars = self.bash_output_max_chars();
        let maintain_project_working_dir = self
            .configured_environment(MAINTAIN_PROJECT_WORKING_DIR)
            .map(super::environment::enabled_switch);
        let bash_shell = self
            .configured_environment(CLAUDE_CODE_SHELL)
            .map(noa_code_tools::resolve_shell_binary);
        let shell_prefix = self
            .configured_environment(CLAUDE_CODE_SHELL_PREFIX)
            .map(str::to_owned);
        let shell_head_start = self
            .configured_environment(DISABLE_SHELL_HEAD_START)
            .map(|value| value != "1");
        let subprocess_env_scrub = self
            .configured_environment(CLAUDE_CODE_SUBPROCESS_ENV_SCRUB)
            .map(|value| value == "1");
        let script_caps = self
            .configured_environment(CLAUDE_CODE_SCRIPT_CAPS)
            .and_then(noa_code_tools::subprocess::parse_script_caps);
        let bash_edit_diff = self.bash_edit_diff_enabled();
        if let Some(prefix) = &shell_prefix {
            noa_code_tools::subprocess::set_shell_prefix(Some(prefix.clone()));
        }
        if let Some(enabled) = subprocess_env_scrub {
            noa_code_tools::subprocess::set_subprocess_env_scrub(Some(enabled));
        }
        if let Some(tmpdir) = self
            .configured_environment(CLAUDE_CODE_TMPDIR)
            .filter(|value| !value.is_empty())
        {
            noa_code_core::set_internal_temp_dir(Some(PathBuf::from(tmpdir)));
        }
        if let Some(wrapper) = self.process_wrapper() {
            crate::process_wrapper::set_configured(Some(wrapper));
        }
        if let Some(limit) = self.configured_environment(CLAUDE_CODE_TOOL_MEMORY_LIMIT) {
            noa_code_tools::cgroup::set_configured_limit(Some(limit.to_owned()));
        }
        if let Some(exclude) = self.configured_environment(CLAUDE_CODE_TOOL_MEMORY_CGROUP_EXCLUDE) {
            noa_code_tools::cgroup::set_configured_exclude(Some(exclude.to_owned()));
        }
        let rules = Arc::get_mut(&mut self.permissions)
            .expect("launch permissions are configured before sharing");
        if let Some(enabled) = perforce_mode {
            rules.set_perforce_mode(enabled);
        }
        if let Some(include_hidden) = glob_hidden {
            rules.set_glob_hidden(include_hidden);
        }
        if let Some(timeout) = glob_timeout {
            rules.set_glob_timeout(timeout);
        }
        if let Some(builtin) = use_builtin_ripgrep {
            rules.set_use_builtin_ripgrep(builtin);
        }
        if let Some(limit) = bash_output_max_chars {
            rules.set_bash_output_max_chars(limit);
        }
        if let Some(maintain) = maintain_project_working_dir {
            rules.set_maintain_project_working_dir(maintain);
        }
        if let Some(shell) = bash_shell {
            rules.set_bash_shell(shell);
        }
        rules.set_shell_snapshot(std::env::home_dir().map(noa_code_tools::ShellSnapshot::new));
        if let Some(enabled) = shell_head_start {
            rules.set_shell_head_start(enabled);
        }
        if let Some(prefix) = shell_prefix {
            rules.set_shell_prefix(Some(prefix));
        }
        if let Some(enabled) = subprocess_env_scrub {
            rules.set_subprocess_env_scrub(enabled);
        }
        if let Some(caps) = script_caps {
            rules.set_script_caps(caps);
        }
        if let Some(enabled) = bash_edit_diff {
            rules.set_bash_edit_diff_enabled(enabled);
        }
        self.directories.shell_environment = rules.shell_environment().clone();
        if let Some(file) = std::env::var_os(SHELL_ENV_FILE).filter(|file| !file.is_empty())
            && let Err(error) = rules.shell_environment().load_base(Path::new(&file))
        {
            eprintln!("noa-code: cannot load {SHELL_ENV_FILE}: {error}");
        }
    }
}

fn add_cli_grants(
    rules: &mut PermissionRules,
    summary: &mut Vec<String>,
    cwd: &Path,
    grants: &[String],
) -> Result<(), String> {
    for flag in grants {
        summary.push(format!("--allowedTools · allow · {}", tui::safe_text(flag)));
        let mut start = 0;
        let mut depth: usize = 0;
        for (position, ch) in flag.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth = depth
                        .checked_sub(1)
                        .ok_or("unbalanced --allowedTools rule")?
                }
                ch if depth == 0 && (ch == ',' || ch.is_whitespace()) => {
                    let part = &flag[start..position];
                    if !part.is_empty() {
                        rules.add_cli_allow_rules(cwd, [part])?;
                    }
                    start = position + ch.len_utf8();
                }
                _ => {}
            }
        }
        if depth != 0 {
            return Err("unbalanced --allowedTools rule".into());
        }
        if start < flag.len() {
            rules.add_cli_allow_rules(cwd, [&flag[start..]])?;
        }
    }
    Ok(())
}

fn resolve_permission_mode(
    rules: &mut PermissionRules,
    cli_mode: Option<ClaudePermissionMode>,
    native: Option<PermissionMode>,
    saved: Option<&str>,
    restricted: bool,
) -> Result<(PermissionMode, &'static str), String> {
    let explicit = cli_mode.or_else(|| saved.and_then(|mode| mode.parse().ok()));
    if native.is_none()
        && let Some(mode) = explicit
    {
        rules.set_mode(Some(mode))?;
        return Ok((mode.sandbox_mode(), mode.name()));
    }
    let configured = rules
        .configured_mode()
        .or(restricted.then_some(ClaudePermissionMode::Manual));
    if let Some(mode) = native {
        if mode == PermissionMode::Full {
            rules.validate_mode(ClaudePermissionMode::BypassPermissions)?;
        }
        rules.set_mode(None)?;
        return Ok((mode, mode.name()));
    }
    if let Some(saved) = saved {
        let mode = crate::parse_mode(saved)
            .map_err(|error| format!("invalid saved permissions: {error}"))?;
        if mode == PermissionMode::Full {
            rules.validate_mode(ClaudePermissionMode::BypassPermissions)?;
        }
        rules.set_mode(configured)?;
        return Ok((mode, mode.name()));
    }
    rules.set_mode(configured)?;
    Ok(configured.map_or(
        (
            PermissionMode::WorkspaceWrite,
            PermissionMode::WorkspaceWrite.name(),
        ),
        |mode| (mode.sandbox_mode(), mode.name()),
    ))
}
