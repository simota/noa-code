use std::borrow::Cow;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use noa_code_core::Image;
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};

use super::super::context::escape_rule_path;
use super::super::{MODEL_AUTH_ENV, git, mocks};
use super::Runner;
use super::accounting::{CallRole, ModelOutput, RunAccounting, estimated_cost};
use super::outcome::RunError;
use super::tools::grant_tool;

impl Runner<'_> {
    pub(super) async fn child(
        &self,
        invocation: Invocation<'_>,
        accounting: &RunAccounting<'_>,
        role: CallRole,
    ) -> Result<Execution, RunError> {
        if self.interrupt.requested() {
            return Err("Eval interrupted".into());
        }
        let temp_home = invocation
            .home
            .is_none()
            .then(noa_code_tools::tempdir)
            .transpose()
            .map_err(|error| error.to_string())?;
        let home = invocation
            .home
            .unwrap_or_else(|| temp_home.as_ref().expect("temporary model home").path());
        let (mut command, input) = self.child_command(&invocation, home)?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("Cannot start eval model: {error}"))?;
        let mut stdin = child.stdin.take().expect("piped eval stdin");
        let mut output = ModelOutput {
            stream: BufReader::new(child.stdout.take().expect("piped eval stdout")),
            bytes: Vec::new(),
            frame_start: 0,
        };
        let mut recordings = Vec::new();
        let cost_ceiling = &AtomicBool::new(false);
        let input = async move { stdin.write_all(&input).await };
        let monitor = async {
            let abort = async {
                match invocation.mocks {
                    Some(mocks) => mocks.wait_for_abort().await,
                    None => std::future::pending().await,
                }
            };
            let agent_mocks = async {
                match invocation.mocks {
                    Some(mocks) => {
                        mocks
                            .serve(4 * invocation.turns, &mut recordings, |prompt| async move {
                                if self.budget.hit() {
                                    cost_ceiling.store(true, Ordering::Relaxed);
                                    return Err(RunError::CostCeiling.message().to_owned());
                                }
                                self.judge(invocation.work, Prompt::Text(&prompt), accounting)
                                    .await
                            })
                            .await
                    }
                    None => std::future::pending().await,
                }
            };
            let reason = tokio::select! {
                status = child.wait() => return Ok::<_, String>((status.map_err(|error| error.to_string())?, None)),
                abort = abort => abort,
                served = agent_mocks => Err(served.expect_err("the mock broker runs until stopped")),
            };
            let status = crate::shutdown::stop_print_child(&mut child)
                .await
                .map_err(|error| error.to_string())?;
            Ok((status, Some(reason)))
        };
        let completed = tokio::time::timeout(
            Duration::from_secs(invocation.timeout as u64),
            self.interrupt.until(async {
                tokio::join!(
                    input,
                    output.read(self.diagnostics, accounting.label, &role),
                    monitor
                )
            }),
        )
        .await;
        let timed_out = completed.is_err();
        let finished = match completed {
            Ok(Some((input, read, termination))) => read
                .map_err(|error| error.to_string())
                .and(termination)
                .and_then(|finished| {
                    if input.is_err() && output.bytes.is_empty() {
                        Err("Eval model closed before reading the prompt".into())
                    } else {
                        Ok(finished)
                    }
                }),
            _ => {
                let (status, _) = tokio::join!(
                    crate::shutdown::stop_print_child(&mut child),
                    tokio::time::timeout(
                        Duration::from_secs(4),
                        output.read(self.diagnostics, accounting.label, &role),
                    ),
                );
                match status {
                    Ok(status) if timed_out => Ok((status, None)),
                    Ok(_) => Err("Eval interrupted".into()),
                    Err(error) => Err(format!("Cannot stop eval model: {error}")),
                }
            }
        };
        let transcript = String::from_utf8_lossy(&output.bytes).into_owned();
        let rows: Vec<Value> = transcript
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let terminal = rows.iter().rev().find(|row| row["type"] == "result");
        self.record_usage(&rows, terminal, accounting, &role, invocation.trace_path)?;
        let (status, stopped) = finished?;
        let aborted = match (stopped, invocation.mocks) {
            (Some(Err(_)), _) if cost_ceiling.load(Ordering::Relaxed) => {
                return Err(RunError::CostCeiling);
            }
            (Some(reason), _) => Some(reason?),
            (None, Some(mocks)) => mocks.abort()?,
            (None, None) => None,
        };
        if let Some(abort) = aborted {
            return Ok(Execution {
                answer: String::new(),
                transcript,
                rows,
                mock_calls: String::new(),
                error: None,
                abort: Some(abort),
                recordings: Vec::new(),
            });
        }
        let error = completion_error(&rows, terminal, timed_out, status, invocation.timeout)?;
        let (answer, error) = if let Some(message) = error {
            if matches!(role, CallRole::Judge) {
                return Err(message.into());
            }
            recordings.clear();
            (
                last_assistant_text(&rows),
                Some(RunError::Gradable(message)),
            )
        } else {
            let result = terminal.expect("successful eval result");
            (
                result["result"].as_str().unwrap_or_default().to_owned(),
                None,
            )
        };
        Ok(Execution {
            answer,
            transcript,
            rows,
            mock_calls: invocation
                .mocks
                .map(mocks::Invocation::calls)
                .transpose()?
                .unwrap_or_default(),
            error,
            abort: None,
            recordings,
        })
    }

    fn child_command<'p>(
        &self,
        invocation: &Invocation<'p>,
        home: &Path,
    ) -> Result<(tokio::process::Command, Cow<'p, [u8]>), RunError> {
        let mut command = self.base_command(invocation, home);
        command
            .envs(invocation.env.iter().map(|(key, value)| (key, value)))
            .args([
                "--restricted",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--setting-sources",
                "",
                "--print",
                "--output-format",
                "stream-json",
                "--verbose",
                "--tools",
                invocation.tools,
            ])
            .arg("--settings")
            .arg(
                json!({
                    "disableAllHooks": invocation.hook_plugins.is_empty(),
                    "disableSkillShellExecution": true,
                    "permissions": {"deny": invocation.deny_fixture_writes},
                })
                .to_string(),
            )
            .arg("--max-turns")
            .arg(invocation.turns.to_string());
        for grant in invocation.grants {
            let name = grant_tool(grant);
            if let Some((tool, pattern)) = grant
                .strip_suffix(')')
                .and_then(|rule| rule.split_once('('))
                && tool.eq_ignore_ascii_case("Read")
                && pattern.starts_with("//")
            {
                command.arg(format!("--eval-read-grant={pattern}"));
                command.arg(format!("--allowedTools=Read({pattern})"));
            } else if let Some(tool) = crate::web_tools::TOOLS
                .iter()
                .map(|tool| tool.name())
                .find(|tool| tool.eq_ignore_ascii_case(name))
            {
                command.arg(format!("--allowedTools={tool}{}", &grant[name.len()..]));
            } else {
                command.arg(format!("--allowedTools={grant}"));
            }
        }
        if let Some(model) = invocation.model {
            command.args(["--model", model]);
        }
        if let Some(append) = invocation.append {
            command.args(["--append-system-prompt", append]);
        }
        for plugin in invocation.plugins {
            command.arg("--plugin-dir").arg(plugin);
            if invocation.tools.split(',').any(|tool| tool == "Read") {
                let pattern = snapshot_read_pattern(plugin)?;
                command.arg(format!("--eval-read-grant={pattern}"));
                command.arg(format!("--allowedTools=Read({pattern})"));
            }
        }
        for (snapshot, plugin) in invocation.plugins.iter().zip(invocation.hook_plugins) {
            command.arg("--eval-hook-plugin").arg(snapshot).arg(plugin);
        }
        if let Some(history) = invocation.history {
            command.arg("--eval-history").arg(history);
        }
        if let Some(mocks) = invocation.mocks {
            command.arg("--mcp-config").arg(&mocks.config);
            for tool in &mocks.tools {
                command.arg(format!("--allowedTools={tool}"));
            }
        }
        for plugin in invocation.real_plugins {
            command.arg("--eval-mcp-plugin").arg(plugin);
        }
        for rule in invocation.denied_rules {
            command.arg(format!("--disallowedTools={rule}"));
        }
        let input = match invocation.prompt {
            Prompt::Text(text) => Cow::Borrowed(text.as_bytes()),
            Prompt::WithImage { text, image } => {
                let frame = json!({
                    "type":"user",
                    "parent_tool_use_id":null,
                    "message":{"role":"user","content":[
                        {"type":"text","text":text},
                        {"type":"image","source":{
                            "type":"base64","media_type":image.media_type(),"data":image.base64()
                        }},
                    ]}
                });
                let mut bytes = frame.to_string().into_bytes();
                if bytes.len() > crate::print_input::MAX_FRAME_BYTES {
                    return Err("Judge rubric and image exceed the input frame size limit".into());
                }
                bytes.push(b'\n');
                command.args(["--input-format", "stream-json"]);
                Cow::Owned(bytes)
            }
        };
        Ok((command, input))
    }

    fn base_command(&self, invocation: &Invocation<'_>, home: &Path) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(self.binary);
        command
            .current_dir(invocation.work)
            .env_clear()
            .process_group(0)
            .kill_on_drop(true)
            .env("HOME", home)
            .env("CLAUDE_CONFIG_DIR", home.join("config"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("TMPDIR", invocation.temp.unwrap_or(home));
        const INHERIT: &[&str] = &[
            "PATH",
            "LANG",
            "LC_ALL",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "no_proxy",
            "SSL_CERT_FILE",
            "SSL_CERT_DIR",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_MODEL",
            "ANTHROPIC_DEFAULT_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_FABLE_MODEL",
            "ANTHROPIC_SMALL_FAST_MODEL",
            "OPENAI_BASE_URL",
            "OPENAI_MODEL",
            "NOA_CODE_PROVIDER",
            "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
            "AZURE_TENANT_ID",
            "AZURE_CLIENT_ID",
            "AZURE_TOKEN_CREDENTIALS",
            "AZURE_AUTHORITY_HOST",
            "IDENTITY_ENDPOINT",
        ];
        for (key, value) in std::env::vars_os() {
            if INHERIT
                .iter()
                .chain(crate::settings::WEB_TOOL_ENVIRONMENT)
                .chain(MODEL_AUTH_ENV)
                .any(|name| key == *name)
                || key.to_str().is_some_and(|key| {
                    key.starts_with("EVAL_") || crate::providers::cloud_gateway_environment(key)
                })
            {
                command.env(key, value);
            }
        }
        git::configure_child(&mut command);
        command
    }

    fn record_usage(
        &self,
        rows: &[Value],
        terminal: Option<&Value>,
        accounting: &RunAccounting<'_>,
        role: &CallRole,
        trace_path: Option<&Path>,
    ) -> Result<(), RunError> {
        let cost = terminal
            .and_then(|row| row["total_cost_usd"].as_f64())
            .unwrap_or_else(|| estimated_cost(rows));
        let turns = terminal
            .and_then(|row| row["num_turns"].as_u64())
            .unwrap_or_else(|| {
                rows.iter()
                    .filter(|row| row["type"] == "assistant" && row["is_api_error_message"] != true)
                    .count() as u64
            });
        self.budget.add(cost);
        {
            let mut stats = match role {
                CallRole::Candidate => &accounting.candidate,
                CallRole::Judge => &accounting.judge,
            }
            .lock()
            .expect("eval call usage");
            stats.cost += cost;
            stats.turns += turns;
            if let Some(path) = trace_path {
                write_trace(path, rows).map_err(|error| {
                    format!("Cannot write eval trace {}: {error}", path.display())
                })?;
                stats.trace_path = Some(path.to_owned());
            }
        }
        Ok(())
    }
}

fn completion_error(
    rows: &[Value],
    terminal: Option<&Value>,
    timed_out: bool,
    status: std::process::ExitStatus,
    timeout: usize,
) -> Result<Option<String>, RunError> {
    let api_error = match terminal {
        Some(result) => {
            (result["terminal_reason"] == "api_error").then_some(&result["api_error_kind"])
        }
        None => rows
            .iter()
            .rfind(|row| row["type"] == "assistant")
            .filter(|row| row["is_api_error_message"] == true)
            .map(|row| &row["error"]),
    };
    if let Some(kind) = api_error {
        return Err(match kind.as_str() {
            Some("authentication_failed") => RunError::Authentication,
            kind => RunError::Api(format!(
                "Eval model API error: {}",
                kind.unwrap_or("unknown")
            )),
        });
    }
    Ok(if timed_out {
        Some(format!("Timed out after {}s", timeout))
    } else if let Some(result) = terminal {
        (result["is_error"] == true || !status.success()).then(|| {
            format!(
                "Eval model ended with {}",
                result["terminal_reason"]
                    .as_str()
                    .or(result["subtype"].as_str())
                    .unwrap_or("an error")
            )
        })
    } else if !status.success() {
        Some(format!("Eval model exited ({status})"))
    } else {
        return Err("Eval model exited without a result".into());
    })
}

fn last_assistant_text(rows: &[Value]) -> String {
    rows.iter()
        .rev()
        .filter(|row| row["type"] == "assistant" && row["is_api_error_message"] != true)
        .filter_map(|row| row["message"]["content"].as_array())
        .map(|blocks| {
            blocks
                .iter()
                .filter(|block| block["type"] == "text")
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .find(|text| !text.is_empty())
        .unwrap_or_default()
}

fn snapshot_read_pattern(plugin: &Path) -> Result<String, RunError> {
    let root = plugin.canonicalize().map_err(|error| error.to_string())?;
    let root = root
        .to_str()
        .filter(|path| !path.contains(['\r', '\n']))
        .ok_or("Eval plugin snapshot path must be a single UTF-8 line")?;
    Ok(format!("/{}/**", escape_rule_path(root)))
}

pub(super) struct Invocation<'a> {
    pub(super) work: &'a Path,
    pub(super) home: Option<&'a Path>,
    pub(super) temp: Option<&'a Path>,
    pub(super) prompt: Prompt<'a>,
    pub(super) plugins: &'a [PathBuf],
    pub(super) hook_plugins: &'a [PathBuf],
    pub(super) model: Option<&'a str>,
    pub(super) tools: &'a str,
    pub(super) grants: &'a [&'a str],
    pub(super) append: Option<&'a str>,
    pub(super) turns: usize,
    pub(super) timeout: usize,
    pub(super) env: &'a [(String, String)],
    pub(super) mocks: Option<&'a mocks::Invocation>,
    pub(super) real_plugins: &'a [PathBuf],
    pub(super) denied_rules: &'a [&'a str],
    pub(super) history: Option<&'a Path>,
    pub(super) deny_fixture_writes: &'a [String],
    pub(super) trace_path: Option<&'a Path>,
}

#[derive(Clone, Copy)]
pub(super) enum Prompt<'a> {
    Text(&'a str),
    WithImage { text: &'a str, image: &'a Image },
}

fn write_trace(path: &Path, rows: &[Value]) -> io::Result<()> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let mut output = BufWriter::new(file);
    for row in rows {
        if row["is_api_error_message"] == true {
            continue;
        }
        if row["type"] == "result" && row["is_error"] == true {
            let mut result = row.as_object().expect("eval result object").clone();
            result.remove("result");
            result.remove("errors");
            serde_json::to_writer(&mut output, &result)?;
        } else {
            serde_json::to_writer(&mut output, row)?;
        }
        output.write_all(b"\n")?;
    }
    output.flush()
}

pub(super) struct Execution {
    pub(super) answer: String,
    pub(super) transcript: String,
    pub(super) rows: Vec<Value>,
    pub(super) mock_calls: String,
    pub(super) error: Option<RunError>,
    pub(super) abort: Option<mocks::Abort>,
    pub(super) recordings: Vec<mocks::Recording>,
}

impl Execution {
    pub(super) fn tools(&self) -> impl Iterator<Item = &Value> {
        self.rows
            .iter()
            .filter(|row| row["type"] == "assistant")
            .flat_map(|row| row["message"]["content"].as_array().into_iter().flatten())
            .filter(|block| block["type"] == "tool_use")
    }
}
