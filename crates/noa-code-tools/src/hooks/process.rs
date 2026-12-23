use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::{Output, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::{ChildGroup, stream_tail};

use super::capture::active_capture;
use super::command::Shell;
use super::{CommandHook, SHELL_ENV_FILE, apply_trace_context, strip_otel_env};

impl CommandHook {
    pub(super) async fn capture_in(
        &self,
        cwd: &Path,
        input: &[u8],
        default_timeout: Duration,
        capture_prefix: bool,
        environment: Option<&Path>,
        terminal: Option<(u16, u16)>,
    ) -> io::Result<Output> {
        let captured = active_capture();
        if let Some(captured) = &captured {
            captured.begin();
        }
        let mut command = self.prepared_command(
            cwd,
            input,
            capture_prefix || captured.is_some(),
            environment,
            terminal,
        )?;
        let run = async {
            let mut child = command.spawn()?;
            crate::cgroup::attach_pid(child.id(), crate::cgroup::ProcessKind::Hooks, false);
            let mut group = ChildGroup(child.id().map(|pid| pid as i32));
            let mut stdin = child.stdin.take().expect("piped hook input");
            let mut stdout = child.stdout.take().expect("piped hook output");
            let stderr = child.stderr.take();
            let deliver = async move {
                match stdin.write_all(input).await {
                    Err(error) if error.kind() == ErrorKind::BrokenPipe => Ok(()),
                    result => result,
                }
            };
            let read_output = async {
                if let Some(captured) = &captured {
                    let limit = if capture_prefix {
                        40_004
                    } else {
                        4 * crate::BASH_MAX_OUTPUT_CHARS
                    };
                    return capture_stream(stdout, &captured.stdout, capture_prefix, limit).await;
                }
                if capture_prefix {
                    let mut prefix = Vec::new();
                    (&mut stdout).take(40_004).read_to_end(&mut prefix).await?;
                    tokio::io::copy(&mut stdout, &mut tokio::io::sink()).await?;
                    return Ok::<_, io::Error>(prefix);
                }
                let mut tail = VecDeque::new();
                stream_tail(stdout, &mut tail).await?;
                Ok(tail.into())
            };
            let read_errors = async {
                let mut tail = VecDeque::new();
                if let Some(stderr) = stderr {
                    if let Some(captured) = &captured {
                        return capture_stream(
                            stderr,
                            &captured.stderr,
                            false,
                            4 * crate::BASH_MAX_OUTPUT_CHARS,
                        )
                        .await;
                    }
                    stream_tail(stderr, &mut tail).await?;
                }
                Ok::<_, io::Error>(tail.into())
            };
            let (status, (), stdout, stderr) =
                tokio::try_join!(child.wait(), deliver, read_output, read_errors,)?;
            if let Some(captured) = &captured {
                captured.status.get_or_init(|| status);
            }
            group.0 = None;
            Ok(Output {
                status,
                stdout,
                stderr,
            })
        };
        if self.background() {
            return run.await;
        }
        let timeout = self.timeout().unwrap_or(default_timeout);
        tokio::time::timeout(timeout, run).await?
    }

    fn prepared_command(
        &self,
        cwd: &Path,
        input: &[u8],
        pipe_stderr: bool,
        environment: Option<&Path>,
        terminal: Option<(u16, u16)>,
    ) -> io::Result<Command> {
        let mut command = self.process(cwd)?;
        let project = self
            .plugin
            .as_ref()
            .map_or(cwd, |plugin| plugin.project.as_path());
        if crate::subprocess::effective_subprocess_env_scrub() {
            crate::subprocess::apply_env_scrub(&mut command);
        }
        command
            .current_dir(cwd)
            .env("CLAUDE_PROJECT_DIR", project)
            .env("CLAUDECODE", "1")
            .env("CLAUDE_CODE_CHILD_SESSION", "1")
            .env("CLAUDE_PID", std::process::id().to_string())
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
            .env_remove(SHELL_ENV_FILE)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if pipe_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true);
        for &name in self.environment_exclusions {
            command.env_remove(name);
        }
        strip_otel_env(&mut command);
        apply_trace_context(&mut command);
        self.peer_socket.apply(&mut command);
        if let Some(session_id) = serde_json::from_slice::<Value>(input)
            .ok()
            .and_then(|value| value.get("session_id")?.as_str().map(str::to_owned))
            .filter(|id| !id.is_empty())
        {
            command.env("CLAUDE_CODE_SESSION_ID", session_id);
        }
        if let Some(plugin) = &self.plugin {
            command.env("CLAUDE_PLUGIN_ROOT", &plugin.root);
            command.envs(plugin.user_config.iter().map(|(key, value)| {
                (
                    format!("CLAUDE_PLUGIN_OPTION_{}", key.to_ascii_uppercase()),
                    value,
                )
            }));
        }
        if let Some(path) = environment {
            command.env(SHELL_ENV_FILE, path);
        }
        if let Some((columns, lines)) = terminal {
            command
                .env("COLUMNS", columns.to_string())
                .env("LINES", lines.to_string());
        }
        unsafe {
            command.pre_exec(|| {
                unsafe extern "C" {
                    fn setsid() -> i32;
                }
                if setsid() < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(command)
    }

    fn process(&self, cwd: &Path) -> io::Result<Command> {
        if self.plugin.is_some() && self.command.contains("${user_config.") {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "Plugin configuration belongs in hook arguments or CLAUDE_PLUGIN_OPTION_* variables",
            ));
        }
        if let Some(args) = &self.args {
            let expand = |value: &str| self.expand_argument(cwd, value);
            let mut command = Command::new(expand(&self.command)?);
            for value in args {
                command.arg(expand(value)?);
            }
            return Ok(command);
        }
        let (shell, args): (&OsStr, &[&str]) = match self.shell {
            None => (OsStr::new("/bin/sh"), &["-c"]),
            Some(Shell::Bash) => (OsStr::new("/bin/bash"), &["-c"]),
            Some(Shell::PowerShell) => (
                OsStr::new("pwsh"),
                &["-NoProfile", "-NonInteractive", "-Command"],
            ),
        };
        let mut command = Command::new(shell);
        if !matches!(self.shell, Some(Shell::PowerShell))
            && let Some(prefix) = crate::subprocess::effective_shell_prefix()
        {
            command
                .args(args)
                .arg(crate::subprocess::wrap_shell_command(
                    &prefix,
                    &self.command,
                ));
        } else {
            command.args(args).arg(&self.command);
        }
        Ok(command)
    }

    fn expand_argument(&self, cwd: &Path, mut text: &str) -> io::Result<std::ffi::OsString> {
        let mut argument = std::ffi::OsString::new();
        let project = self
            .plugin
            .as_ref()
            .map_or(cwd, |plugin| plugin.project.as_path());
        while let Some((prefix, rest)) = text.split_once("${") {
            argument.push(prefix);
            if let Some(tail) = rest.strip_prefix("CLAUDE_PROJECT_DIR}") {
                argument.push(project);
                text = tail;
            } else if let Some(plugin) = &self.plugin
                && let Some(tail) = rest.strip_prefix("CLAUDE_PLUGIN_ROOT}")
            {
                argument.push(&plugin.root);
                text = tail;
            } else if let Some(plugin) = &self.plugin
                && let Some((key, tail)) = rest
                    .strip_prefix("user_config.")
                    .and_then(|rest| rest.split_once('}'))
            {
                let value = plugin.user_config.get(key).ok_or_else(|| {
                    io::Error::new(
                        ErrorKind::InvalidInput,
                        format!("Hook plugin option {key:?} is unset"),
                    )
                })?;
                argument.push(value);
                text = tail;
            } else {
                argument.push("${");
                text = rest;
            }
        }
        argument.push(text);
        Ok(argument)
    }
}

async fn capture_stream(
    mut reader: impl AsyncRead + Unpin,
    captured: &Mutex<Vec<u8>>,
    prefix: bool,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let mut chunk = [0; 8192];
    loop {
        let len = reader.read(&mut chunk).await?;
        let mut captured = captured.lock().expect("hook stream");
        if len == 0 {
            return Ok(captured.clone());
        }
        if prefix {
            let len = len.min(limit - captured.len());
            captured.extend_from_slice(&chunk[..len]);
        } else {
            let discard = (captured.len() + len).saturating_sub(limit);
            captured.drain(..discard);
            captured.extend_from_slice(&chunk[..len]);
        }
    }
}
