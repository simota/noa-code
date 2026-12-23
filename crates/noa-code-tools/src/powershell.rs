use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::permissions::{self, PermissionRules, canonical_or_requested, normalize};
use crate::{
    Approval, ApprovalRequest, BASH_DEFAULT_TIMEOUT_SECS, ChildGroup, cgroup, hooks, keep_tail,
    parse, read_stream_tail, subprocess,
};

pub fn find_pwsh() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join("pwsh");
        if let Ok(metadata) = std::fs::metadata(&candidate)
            && metadata.is_file()
            && metadata.permissions().mode() & 0o111 != 0
        {
            return Some(candidate);
        }
    }
    None
}

pub fn disable_powershell_cmd_rm_deny() -> bool {
    std::env::var_os("CLAUDE_CODE_DISABLE_POWERSHELL_CMD_RM_DENY").is_some_and(|value| value == "1")
}

#[derive(Clone)]
pub struct PowerShell {
    approve: Approval,
    rules: Arc<PermissionRules>,
    binary: Option<PathBuf>,
}

impl PowerShell {
    pub fn new(approve: Approval, rules: Arc<PermissionRules>) -> Self {
        Self {
            approve,
            rules,
            binary: None,
        }
    }

    pub fn with_binary(mut self, path: PathBuf) -> Self {
        self.binary = Some(path);
        self
    }

    fn resolve_binary(&self) -> Option<PathBuf> {
        self.binary.clone().or_else(find_pwsh)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PowerShellInput {
    command: String,
    #[serde(default)]
    description: Option<String>,
    timeout: Option<u64>,
    #[serde(default)]
    run_in_background: bool,
}

#[async_trait]
impl Tool for PowerShell {
    fn available(&self) -> bool {
        self.rules.permits_tool("PowerShell") && self.resolve_binary().is_some()
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn interruptible(&self) -> bool {
        true
    }

    fn result_char_limit(&self, _output: &ToolOutput) -> usize {
        noa_code_core::TOOL_RESULT_MAX_CHARS
            .max(self.rules.bash_output_max_chars().saturating_add(1_024))
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "PowerShell".into(),
            description: "Run a command with PowerShell (pwsh) in the working directory.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "description": {"type": "string"},
                    "timeout": {"type": "integer", "minimum": 1, "description": "Timeout in milliseconds. Default 120000"},
                    "run_in_background": {"type": "boolean"}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        if !self.rules.permits_tool("PowerShell") {
            return ToolOutput::rejected("PowerShell is denied by the active permission rules.");
        }
        let args: PowerShellInput = match parse(input.clone()) {
            Ok(args) => args,
            Err(error) => return error,
        };
        let _ = (&args.description, args.run_in_background);
        if args.timeout == Some(0) {
            return ToolOutput::rejected("timeout must be at least 1 millisecond");
        }
        let Some(pwsh) = self.resolve_binary() else {
            return ToolOutput::error("PowerShell (pwsh) is not available on PATH.");
        };
        let home = std::env::home_dir();
        if let Some(reason) = check_powershell_removal(
            &args.command,
            &cx.cwd,
            home.as_deref(),
            disable_powershell_cmd_rm_deny(),
        ) {
            return ToolOutput::rejected(reason);
        }
        let access = self
            .rules
            .bash_command_access("PowerShell", &args.command, false);
        let access = if access == permissions::Access::Ask && self.rules.prompts_disabled() {
            permissions::Access::Deny
        } else {
            access
        };
        if let Err(error) = access
            .check_input(
                self.approve,
                ApprovalRequest::Tool {
                    name: "PowerShell",
                    target: &args.command,
                },
                &input,
            )
            .await
        {
            return error;
        }
        let env_scrub = self.rules.subprocess_env_scrub();
        if env_scrub && let Err(reason) = self.rules.check_script_caps(&args.command) {
            return ToolOutput::rejected(reason);
        }
        let timeout = args
            .timeout
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_secs(BASH_DEFAULT_TIMEOUT_SECS));
        let max_output_chars = self.rules.bash_output_max_chars();
        let mut command = Command::new(&pwsh);
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", &args.command])
            .current_dir(&cx.cwd)
            .process_group(0)
            .env("CLAUDECODE", "1")
            .env("CLAUDE_CODE_CHILD_SESSION", "1")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
            .env_remove("AWS_BEARER_TOKEN_BEDROCK")
            .env_remove("ANTHROPIC_AWS_API_KEY")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
            .env_remove("OPENAI_API_KEY")
            .env_remove("TYPESAFE_API_KEY")
            .env_remove("BASH_ENV")
            .env_remove("ENV")
            .env_remove(hooks::SHELL_ENV_FILE)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if env_scrub {
            subprocess::apply_env_scrub(&mut command);
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return ToolOutput::error(format!("spawn failed: {error}")),
        };
        cgroup::attach_pid(child.id(), cgroup::ProcessKind::Tool, false);
        let mut group = ChildGroup(child.id().map(|pid| pid as i32));
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (mut stdout_tail, mut stderr_tail) = (VecDeque::new(), VecDeque::new());
        let shell_output = hooks::shell_output();
        let separate_streams = shell_output
            .as_ref()
            .is_some_and(hooks::ShellOutput::separate_streams);
        let work = async {
            tokio::try_join!(
                child.wait(),
                read_stream_tail(
                    stdout,
                    &mut stdout_tail,
                    shell_output.as_ref(),
                    max_output_chars
                ),
                read_stream_tail(
                    stderr,
                    &mut stderr_tail,
                    shell_output
                        .as_ref()
                        .filter(|output| output.writes_stderr()),
                    max_output_chars,
                ),
            )
        };
        let status = match tokio::time::timeout(timeout, work).await {
            Ok(Ok((status, (), ()))) => {
                group.0 = None;
                status
            }
            Ok(Err(error)) => return ToolOutput::error(format!("wait failed: {error}")),
            Err(_) => {
                return ToolOutput::error(format!(
                    "timed out after {}s and was killed",
                    timeout.as_secs()
                ));
            }
        };
        let stdout = String::from_utf8_lossy(stdout_tail.make_contiguous());
        let stderr = String::from_utf8_lossy(stderr_tail.make_contiguous());
        let code = status
            .code()
            .map_or_else(|| "killed by signal".to_string(), |c| c.to_string());
        let streams = keep_tail(&format!("{stdout}{stderr}"), max_output_chars);
        let text = format!("exit: {code}\n{streams}");
        if separate_streams {
            let output = if status.success() {
                ToolOutput::ok(text)
            } else {
                ToolOutput::error(text)
            };
            output.with_response(json!({
                "stdout": keep_tail(&stdout, max_output_chars),
                "stderr": keep_tail(&stderr, max_output_chars),
                "exitCode": status.code(),
            }))
        } else if status.success() {
            ToolOutput::ok(text).with_response(json!({
                "stdout": streams, "stderr": "", "interrupted": false, "isImage": false
            }))
        } else {
            ToolOutput::error(text)
        }
    }
}

pub fn check_powershell_removal(
    command: &str,
    cwd: &Path,
    home: Option<&Path>,
    disable_cmd_rm_deny: bool,
) -> Option<String> {
    for segment in split_ps_segments(command) {
        let tokens = tokenize_ps(&segment);
        let Some((head, args)) = tokens.split_first() else {
            continue;
        };
        let lower = head.to_ascii_lowercase();
        let exe = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
        if matches!(exe, "remove-item" | "ri") {
            if let Some(reason) = check_remove_item_targets(args, cwd, home) {
                return Some(reason);
            }
        } else if !disable_cmd_rm_deny
            && matches!(exe, "cmd" | "cmd.exe")
            && let Some(reason) = check_cmd_builtin_removal(args, cwd, home)
        {
            return Some(reason);
        }
    }
    None
}

fn check_remove_item_targets(args: &[String], cwd: &Path, home: Option<&Path>) -> Option<String> {
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        if lower == "-path" || lower == "-literalpath" {
            continue;
        }
        if lower.starts_with('-') {
            if matches!(
                lower.as_str(),
                "-filter" | "-include" | "-exclude" | "-credential"
            ) {
                skip_next = true;
            }
            continue;
        }
        if is_wildcard_removal_target(arg) {
            return Some(format!(
                "PowerShell Remove-Item with wildcard target {arg:?} is denied."
            ));
        }
        if is_system_path(arg, cwd, home) {
            return Some(format!(
                "PowerShell Remove-Item on system path {arg:?} is denied."
            ));
        }
    }
    None
}

fn check_cmd_builtin_removal(args: &[String], cwd: &Path, home: Option<&Path>) -> Option<String> {
    let pos = args
        .iter()
        .position(|arg| arg.eq_ignore_ascii_case("/c") || arg.eq_ignore_ascii_case("/k"))?;
    let tail = &args[pos + 1..];
    let subtokens: Vec<String> = if tail.len() == 1 {
        tokenize_ps(&tail[0])
    } else {
        tail.to_vec()
    };
    let (builtin, rest) = subtokens.split_first()?;
    if !matches!(
        builtin.to_ascii_lowercase().as_str(),
        "rd" | "rmdir" | "del" | "erase"
    ) {
        return None;
    }
    for arg in rest {
        if arg.starts_with('/') && !arg.starts_with("//") && arg.len() <= 3 {
            continue;
        }
        let collapsed = collapse_ps_var_after_literal(arg);
        let stripped = collapsed
            .trim_end_matches('*')
            .trim_end_matches(['\\', '/']);
        let target = if stripped.is_empty()
            && (collapsed.starts_with('/') || collapsed.starts_with('\\'))
        {
            "/"
        } else if collapsed.len() >= 2 && collapsed.as_bytes()[1] == b':' && stripped.len() == 2 {
            &collapsed[..3.min(collapsed.len())]
        } else {
            stripped
        };
        if is_system_path(target, cwd, home) {
            return Some(format!(
                "PowerShell cmd removal built-in {builtin:?} on system path {arg:?} is denied."
            ));
        }
    }
    None
}

fn collapse_ps_var_after_literal(target: &str) -> String {
    let mut out = String::with_capacity(target.len());
    let mut chars = target.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '$' && !out.is_empty() {
            if chars.peek() == Some(&'{') {
                chars.next();
                for inner in chars.by_ref() {
                    if inner == '}' {
                        break;
                    }
                }
            } else {
                while chars
                    .peek()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
                {
                    chars.next();
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_wildcard_removal_target(target: &str) -> bool {
    let trimmed = target.trim();
    trimmed == "*"
        || trimmed.ends_with("/*")
        || trimmed.ends_with("\\*")
        || trimmed.ends_with("/*/")
        || trimmed.ends_with("\\*\\")
}

fn is_system_path(target: &str, cwd: &Path, home: Option<&Path>) -> bool {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return false;
    }
    if is_windows_system_path(trimmed) {
        return true;
    }
    if trimmed == "~" || trimmed == "$HOME" || trimmed == "$env:HOME" {
        return true;
    }
    let resolved = if let Some(rest) = trimmed.strip_prefix("~/") {
        home.map(|h| h.join(rest))
    } else if trimmed.starts_with('/') {
        Some(PathBuf::from(trimmed))
    } else {
        Some(cwd.join(trimmed))
    };
    let Some(path) = resolved else {
        return false;
    };
    let check =
        |resolved: PathBuf| resolved.components().count() <= 2 || home == Some(resolved.as_path());
    check(normalize(&path)) || check(normalize(&canonical_or_requested(&path)))
}

fn is_windows_system_path(target: &str) -> bool {
    let normalized = target
        .strip_prefix("\\\\?\\")
        .or_else(|| target.strip_prefix("\\\\.\\"))
        .unwrap_or(target);
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = normalized[2..].trim_matches(['\\', '/']);
        if rest.is_empty() {
            return true;
        }
        return !rest.contains(['\\', '/']);
    }
    false
}

fn split_ps_segments(command: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut chars = command.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            current.push(ch);
            if ch == '`' && q == '"' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                current.push(ch);
            }
            ';' | '\n' => {
                segments.push(std::mem::take(&mut current));
            }
            '&' | '|' => {
                if chars.peek() == Some(&ch) {
                    chars.next();
                }
                segments.push(std::mem::take(&mut current));
            }
            _ => current.push(ch),
        }
    }
    if !current.trim().is_empty() {
        segments.push(current);
    }
    segments
}

fn tokenize_ps(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut quote = None;
    let mut chars = segment.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '`' && q == '"' {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            } else if ch == q {
                quote = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                in_token = true;
            }
            ch if ch.is_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            _ => {
                current.push(ch);
                in_token = true;
            }
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_cmd_rm_deny_blocks_system_paths_unless_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let cwd = dir.path().join("workspace");

        assert!(
            check_powershell_removal("cmd /c rd /s /q C:\\Users", &cwd, Some(&home), false)
                .is_some()
        );
        assert!(
            check_powershell_removal("cmd /c rd /s /q \"C:\\$name\"", &cwd, Some(&home), false)
                .is_some()
        );
        assert!(
            check_powershell_removal("cmd /c del /q C:\\*", &cwd, Some(&home), false).is_some()
        );
        assert!(
            check_powershell_removal("cmd /c del /q dist\\*", &cwd, Some(&home), false).is_none()
        );

        assert!(
            check_powershell_removal("cmd /c rd /s /q C:\\Users", &cwd, Some(&home), true)
                .is_none()
        );
        assert!(
            check_powershell_removal("Remove-Item -Recurse /usr", &cwd, Some(&home), true)
                .is_some()
        );
        assert!(
            check_powershell_removal("Remove-Item -Recurse $dir/*", &cwd, Some(&home), true)
                .is_some()
        );
    }

    #[tokio::test]
    async fn powershell_tool_executes_command_through_pwsh_binary() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().canonicalize().unwrap();
        let fake_pwsh = cwd.join("pwsh");
        crate::subprocess::write_executable(&fake_pwsh, "#!/bin/sh\nprintf 'pwsh:%s\\n' \"$4\"\n")
            .unwrap();

        let tool = PowerShell::new(|_| true, Arc::default()).with_binary(fake_pwsh);
        assert!(tool.available());
        let out = tool
            .run(
                json!({"command":"Write-Output hello"}),
                &ToolContext { cwd: cwd.clone() },
            )
            .await;
        assert!(!out.is_error, "{out:?}");
        assert!(out.content.contains("pwsh:Write-Output hello"), "{out:?}");

        let denied = tool
            .run(
                json!({"command":"cmd /c rd /s /q C:\\Users"}),
                &ToolContext { cwd },
            )
            .await;
        assert!(denied.is_error, "{denied:?}");
    }
}
