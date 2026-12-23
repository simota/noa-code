use std::io;
use std::path::Path;
use std::process::Output;
use std::time::Duration;

use serde_json::Value;

use super::command::Shell;
use super::start_output;
use super::{
    CommandHook, HookEnvironmentFile, HookOnce, ShellEnvironment, ShellEnvironmentScope,
    command_event_timeout,
};

#[derive(Debug, PartialEq, Eq)]
pub enum AsyncCommandOutput {
    Context(Vec<u8>),
    Rewake(String),
}

pub enum PreCompactOutput {
    Instructions(String),
    Blocked(String),
}

impl CommandHook {
    pub async fn run_async(
        &self,
        cwd: &Path,
        input: &[u8],
        timeout: Duration,
        environment: Option<HookEnvironmentFile>,
    ) -> io::Result<Option<AsyncCommandOutput>> {
        let path = environment.as_ref().map(|file| file.file.path());
        let output = self.run_capture(cwd, input, timeout, true, path).await?;
        if let Some(file) = environment {
            file.record()?;
        }
        let Some(code) = output.status.code() else {
            return Ok(None);
        };
        if !self.async_rewake || code != 2 {
            return Ok(Some(AsyncCommandOutput::Context(output.stdout)));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let reason = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        let reason = if reason.is_empty() {
            "Hook exited with code 2."
        } else {
            reason
        };
        Ok(Some(AsyncCommandOutput::Rewake(
            reason.chars().take(10_000).collect(),
        )))
    }

    pub fn blocks_on_failure(&self) -> bool {
        self.on_failure.as_deref() == Some("block")
    }

    pub async fn run(&self, cwd: &Path, input: &[u8]) -> io::Result<Option<String>> {
        self.run_with_default_timeout(cwd, input, Duration::from_secs(600))
            .await
    }

    pub async fn worktree_event(&self, cwd: &Path, input: &[u8]) -> io::Result<String> {
        let timeout = self.timeout().unwrap_or(Duration::from_secs(600));
        let output =
            tokio::time::timeout(timeout, self.run_capture(cwd, input, timeout, false, None))
                .await??;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "hook exited with {}",
                output.status
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
            .filter(|&seconds| seconds > 0)
            .map(Duration::from_secs)
    }

    pub async fn run_with_default_timeout(
        &self,
        cwd: &Path,
        input: &[u8],
        default_timeout: Duration,
    ) -> io::Result<Option<String>> {
        let output = self
            .run_capture(cwd, input, default_timeout, false, None)
            .await?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "hook exited with {}",
                output.status
            )));
        }
        let json: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        Ok(json["systemMessage"].as_str().map(str::to_owned))
    }

    pub async fn pre_compact(
        &self,
        cwd: &Path,
        input: &[u8],
    ) -> io::Result<Option<PreCompactOutput>> {
        let output = self
            .run_capture(cwd, input, Duration::from_secs(600), true, None)
            .await?;
        if output.status.code() == Some(2) {
            let message = String::from_utf8_lossy(&output.stderr);
            return Ok(Some(PreCompactOutput::Blocked(limit_compaction_output(
                message.trim(),
            ))));
        }
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "hook exited with {}",
                output.status
            )));
        }
        if let Ok(Value::Object(json)) = serde_json::from_slice::<Value>(&output.stdout) {
            let block = json.get("decision").is_some_and(|value| value == "block")
                && json.get("async") != Some(&Value::Bool(true));
            return Ok(block.then(|| {
                let reason = json
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                PreCompactOutput::Blocked(limit_compaction_output(reason))
            }));
        }
        let message = String::from_utf8_lossy(&output.stdout);
        let message = message.trim();
        Ok((!message.is_empty())
            .then(|| PreCompactOutput::Instructions(limit_compaction_output(message))))
    }

    pub async fn task_event(&self, cwd: &Path, input: &[u8]) -> io::Result<Value> {
        let output = self
            .run_capture(cwd, input, Duration::from_secs(600), true, None)
            .await?;
        if output.status.code() == Some(2) {
            let message = String::from_utf8_lossy(&output.stderr);
            let reason: String = message.trim().chars().take(10_000).collect();
            return Ok(serde_json::json!({"decision":"block","reason":reason}));
        }
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "hook exited with {}",
                output.status
            )));
        }
        Ok(serde_json::from_slice(&output.stdout).unwrap_or(Value::Null))
    }

    pub async fn command_event(
        &self,
        cwd: &Path,
        input: &[u8],
        event: &str,
        valid_output: impl FnOnce(&Value) -> bool,
    ) -> io::Result<Value> {
        let prompt = matches!(
            event,
            "UserPromptSubmit" | "UserPromptExpansion" | "PostModelSwitch"
        );
        let captured = HookOnce::run(
            self.once(),
            async {
                let output = self
                    .capture(cwd, input, command_event_timeout(event), true, None)
                    .await?;
                let stdout = String::from_utf8_lossy(&output.stdout);
                let text = stdout.trim();
                let parsed = if text.starts_with('{') && text.ends_with('}') {
                    serde_json::from_slice::<Value>(&output.stdout)
                        .ok()
                        .filter(valid_output)
                        .map(Some)
                        .ok_or_else(|| io::Error::other("invalid command hook output"))
                } else {
                    Ok(None)
                };
                Ok::<_, io::Error>((output, parsed))
            },
            |result| {
                result.as_ref().is_ok_and(|(output, parsed)| {
                    output.status.success()
                        && parsed.as_ref().is_ok_and(|response| {
                            response
                                .as_ref()
                                .is_none_or(|response| HookOnce::accepts_response(event, response))
                        })
                })
            },
        )
        .await;
        let Some(captured) = captured else {
            return Ok(serde_json::json!({}));
        };
        let (output, parsed) = captured?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stdout = stdout.trim();
        if event == "StopFailure" {
            return Ok(parsed
                .ok()
                .flatten()
                .unwrap_or_else(|| serde_json::json!({})));
        }
        if event == "MessageDisplay" && !output.status.success() {
            return Ok(serde_json::json!({}));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr: String = stderr.trim().chars().take(10_000).collect();
        let continues_turn = matches!(event, "Stop" | "SubagentStop" | "TeammateIdle");
        if output.status.code() == Some(2) {
            return exit_two_reply(event, &output, stdout, stderr, parsed, continues_turn);
        }
        if !output.status.success()
            && (matches!(event, "ConfigChange" | "Elicitation" | "ElicitationResult")
                || self.blocks_on_failure() && !continues_turn
                || !matches!(parsed, Ok(Some(_))))
        {
            let suffix = if stderr.is_empty() {
                String::new()
            } else {
                format!(" ({stderr})")
            };
            return Err(io::Error::other(format!(
                "hook exited with {}{suffix}",
                output.status
            )));
        }
        parsed.map(|answer| {
            answer.unwrap_or_else(|| {
                if prompt && !stdout.is_empty() {
                    serde_json::json!({"hookSpecificOutput":{
                        "hookEventName":event,
                        "additionalContext":stdout.chars().take(10_000).collect::<String>(),
                    }})
                } else {
                    serde_json::json!({})
                }
            })
        })
    }

    pub fn environment_file(
        &self,
        environment: &ShellEnvironment,
        scope: ShellEnvironmentScope,
    ) -> io::Result<Option<HookEnvironmentFile>> {
        if self.args.is_none() && self.shell == Some(Shell::PowerShell) {
            return Ok(None);
        }
        HookEnvironmentFile::new(environment, scope).map(Some)
    }

    pub async fn session_start(
        &self,
        cwd: &Path,
        input: &[u8],
        environment: Option<HookEnvironmentFile>,
    ) -> io::Result<Value> {
        let outcome = HookOnce::run(
            self.once(),
            async {
                let path = environment.as_ref().map(|file| file.file.path());
                let output = self
                    .capture(cwd, input, Duration::from_secs(600), true, path)
                    .await?;
                if let Some(environment) = environment {
                    environment.record()?;
                }
                let stdout = String::from_utf8_lossy(&output.stdout);
                let text = stdout.trim();
                let success = output.status.success();
                let code = output.status.code();
                let reply = match start_output::decode(text) {
                    Ok(Some(reply))
                        if success
                            || code == Some(2)
                            || code.is_some() && !self.blocks_on_failure() =>
                    {
                        reply
                    }
                    Ok(None) if success => serde_json::json!({
                        "hookSpecificOutput": {
                            "hookEventName": "SessionStart",
                            "additionalContext": text,
                        }
                    }),
                    Err(error) if code != Some(2) => return Err(io::Error::other(error)),
                    _ => {
                        return Err(io::Error::other(format!(
                            "hook exited with {}",
                            output.status
                        )));
                    }
                };
                Ok((reply, success))
            },
            |result| {
                result.as_ref().is_ok_and(|(reply, success)| {
                    *success && HookOnce::accepts_response("SessionStart", reply)
                })
            },
        )
        .await;
        outcome.map_or_else(
            || Ok(serde_json::json!({})),
            |result| result.map(|(reply, _)| reply),
        )
    }

    pub async fn directory_event(
        &self,
        cwd: &Path,
        input: &[u8],
        environment: Option<HookEnvironmentFile>,
    ) -> io::Result<Value> {
        let output = self.run_with_environment(cwd, input, environment).await?;
        Ok(serde_json::from_slice(&output).unwrap_or(Value::Null))
    }

    async fn run_with_environment(
        &self,
        cwd: &Path,
        input: &[u8],
        environment: Option<HookEnvironmentFile>,
    ) -> io::Result<Vec<u8>> {
        let path = environment
            .as_ref()
            .map(|environment| environment.file.path());
        let output = self
            .run_capture(cwd, input, Duration::from_secs(600), true, path)
            .await?;
        if let Some(environment) = environment {
            environment.record()?;
        }
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "hook exited with {}",
                output.status
            )));
        }
        Ok(output.stdout)
    }

    async fn run_capture(
        &self,
        cwd: &Path,
        input: &[u8],
        default_timeout: Duration,
        capture_prefix: bool,
        environment: Option<&Path>,
    ) -> io::Result<Output> {
        let outcome = HookOnce::run(
            self.once(),
            self.capture(cwd, input, default_timeout, capture_prefix, environment),
            |result| {
                result.as_ref().is_ok_and(|output| {
                    output.status.success() && {
                        let stdout = String::from_utf8_lossy(&output.stdout);
                        let text = stdout.trim();
                        !(text.starts_with('{') && text.ends_with('}'))
                            || serde_json::from_str(text)
                                .is_ok_and(|response| HookOnce::accepts_response("", &response))
                    }
                })
            },
        )
        .await;
        outcome.unwrap_or_else(|| {
            Ok(Output {
                status: Default::default(),
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        })
    }

    async fn capture(
        &self,
        cwd: &Path,
        input: &[u8],
        default_timeout: Duration,
        capture_prefix: bool,
        environment: Option<&Path>,
    ) -> io::Result<Output> {
        self.capture_in(
            cwd,
            input,
            default_timeout,
            capture_prefix,
            environment,
            None,
        )
        .await
    }

    pub async fn status_line(
        &self,
        cwd: &Path,
        input: &[u8],
        size: (u16, u16),
    ) -> io::Result<String> {
        let output = self
            .capture_in(cwd, input, Duration::from_secs(5), true, None, Some(size))
            .await?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "status line exited with {}",
                output.status
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

fn exit_two_reply(
    event: &str,
    output: &Output,
    stdout: &str,
    stderr: String,
    parsed: io::Result<Option<Value>>,
    continues_turn: bool,
) -> io::Result<Value> {
    if event == "PermissionRequest" {
        return Ok(serde_json::json!({"systemMessage":stderr}));
    }
    if event == "SubagentStart"
        || continues_turn && stdout.is_empty() && {
            let lower = stderr.to_ascii_lowercase();
            lower.contains("no such file") || lower.contains("can't open")
        }
    {
        return Err(io::Error::other(format!(
            "hook exited with {} ({stderr})",
            output.status
        )));
    }
    let mut answer = parsed
        .ok()
        .flatten()
        .unwrap_or_else(|| serde_json::json!({}));
    let reason = if answer["decision"] == "block" {
        answer["reason"].as_str()
    } else if answer["hookSpecificOutput"]["permissionDecision"] == "deny" {
        answer["hookSpecificOutput"]["permissionDecisionReason"].as_str()
    } else {
        None
    }
    .filter(|reason| !reason.trim().is_empty());
    let reason = reason
        .or((!stderr.is_empty()).then_some(stderr.as_str()))
        .or(continues_turn.then_some("Hook exited with code 2"));
    let reason = reason.map(str::to_owned);
    let fields = answer
        .as_object_mut()
        .expect("validated command hook output");
    fields.remove("async");
    if let Some(specific) = fields
        .get_mut("hookSpecificOutput")
        .and_then(Value::as_object_mut)
    {
        specific.remove("permissionDecision");
    }
    if let Some(reason) = reason {
        fields.insert("reason".into(), Value::String(reason));
    }
    fields.insert("decision".into(), Value::String("block".into()));
    Ok(answer)
}

fn limit_compaction_output(text: &str) -> String {
    let Some((end, _)) = text.char_indices().nth(10_000) else {
        return text.to_owned();
    };
    format!("{}\n[PreCompact output truncated]", &text[..end])
}
