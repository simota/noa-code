use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use noa_code_agent::{Agent, Explore, ExploreTask, HARNESS_PROMPT, Observer};
use noa_code_core::{StopReason, Tool, ToolContext, ToolOutput};
use noa_code_noa::{WorkerFiles, control_command};
use noa_code_tools::PermissionRules;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};

use crate::providers::{Api, Backend, GatewaySnapshot};
use crate::tool_selection::Selection;

const WORKER_TIMEOUT: u64 = 300;
const WORKER_TURNS: usize = 24;
const WORKER_CONFIGURATION_LIMIT: u64 = crate::settings::MAX_BYTES as u64 * 12 + 32_768;
static NEXT_WORKER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone)]
pub struct ExplorerOptions {
    pub tools: Selection,
    pub slash_commands: bool,
    pub setting_sources: Option<String>,
    pub permissions: Arc<PermissionRules>,
}

#[derive(Clone)]
struct Worker {
    backend: Backend,
    model: String,
    api: Api,
    cwd: PathBuf,
    use_panes: bool,
    options: ExplorerOptions,
}

pub fn explorer(
    backend: Backend,
    model: String,
    api: Api,
    cwd: PathBuf,
    use_panes: bool,
    options: ExplorerOptions,
) -> Box<dyn Tool> {
    let worker = Worker {
        backend,
        model,
        api,
        cwd,
        use_panes,
        options,
    };
    Box::new(Explore(move |task| {
        let worker = worker.clone();
        Box::pin(async move { worker.run(task).await }) as Pin<Box<dyn Future<Output = _> + Send>>
    }))
}

pub fn exploration_prompt() -> String {
    format!(
        "{HARNESS_PROMPT}\n\nYou are the read-only explorer. Inspect the repository and return a concise summary with paths and line numbers."
    )
}

impl Worker {
    async fn run(self, task: ExploreTask) -> Result<String, String> {
        if self.use_panes
            && self.options.permissions.permits_pane_workers()
            && self
                .options
                .permissions
                .sandbox_mode(noa_code_tools::PermissionMode::WorkspaceWrite)
                != noa_code_tools::PermissionMode::ReadOnly
            && control_command().is_some()
        {
            return self.run_in_noa(task).await;
        }
        if task.worktree {
            return Err("worktree exploration requires a Noa pane and writable permissions".into());
        }
        let mut tools =
            noa_code_tools::session_read_tools(self.options.permissions.clone(), |_| false);
        self.options.tools.filter(&mut tools);
        let agent = Agent {
            client: self
                .backend
                .client(self.api, self.model, "low".into(), false),
            fallback: None,
            tools,
            system: exploration_prompt(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext { cwd: self.cwd },
            additional_directories: self.options.permissions.additional_directories(),
            max_turns: WORKER_TURNS,
            retry: crate::runtime::retry(),
        };
        let outcome = tokio::time::timeout(
            Duration::from_secs(WORKER_TIMEOUT),
            noa_code_tools::with_skill_permissions(
                None,
                Box::pin(agent.run(&task.task, &mut Quiet)),
            ),
        )
        .await
        .map_err(|_| "explorer timed out".to_string())?
        .map_err(|e| e.to_string())?;
        if outcome.stop != StopReason::EndTurn {
            return Err(format!("explorer stopped: {:?}", outcome.stop));
        }
        Ok(outcome.final_text)
    }

    async fn run_in_noa(self, task: ExploreTask) -> Result<String, String> {
        let files = WorkerFiles::prepare(&task.task).map_err(|e| e.to_string())?;
        let socket = files.credential_socket();
        let listener = UnixListener::bind(&socket)
            .map_err(|e| format!("cannot open worker credential socket: {e}"))?;
        let label = format!(
            "explore-{}-{}",
            std::process::id(),
            NEXT_WORKER.fetch_add(1, Ordering::Relaxed)
        );
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let launch_argv = crate::process_wrapper::argv_prefix(&exe).map_err(|e| e.to_string())?;
        let mut spawn = ctl()?;
        spawn.args(["spawn", "--label", &label]);
        if task.worktree {
            spawn.arg("--worktree");
        } else {
            spawn.arg("--cwd").arg(&self.cwd);
        }
        spawn
            .arg("--")
            .args(launch_argv)
            .args([
                "exec",
                "--explorer",
                "--no-compaction",
                "--provider",
                self.backend.name(),
                "--effort",
                "low",
                "--max-turns",
                &WORKER_TURNS.to_string(),
                "--model",
                &self.model,
                "--task-file",
            ])
            .arg(files.task())
            .arg("--credential-socket")
            .arg(socket)
            .args(self.options.tools.arguments());
        if !self.options.slash_commands {
            spawn.arg("--disable-slash-commands");
        }
        if let Some(sources) = &self.options.setting_sources {
            spawn.arg("--setting-sources").arg(sources);
        }
        for directory in self.options.permissions.additional_directories() {
            spawn.arg("--approved-directory").arg(directory);
        }
        let pane = match output(spawn, "spawn", 30)
            .await
            .and_then(|spawned| record(&spawned, "paneId"))
        {
            Ok(pane) => pane,
            Err(error) => {
                let mut list = ctl()?;
                list.args(["ls", "--children"]);
                let list = output(list, "list", 10)
                    .await
                    .map_err(|recovery| format!("{error}; {recovery}"))?;
                response_lines(&list)
                    .find(|item| item["label"] == label)
                    .and_then(|item| item["paneId"].as_str().map(str::to_owned))
                    .ok_or(error)?
            }
        };
        let mut failure_stage = Some("Cannot initialize explorer");
        let result = async {
            let gateway = match &self.api.gateway_reader {
                Some(read) => read()?,
                None => self.api.gateway_snapshot(),
            };
            let transmission = async {
                let (mut stream, _) = listener.accept().await?;
                let mut credentials = gateway.encode();
                credentials["extra_body"] = Value::Object(self.api.request_extra_body());
                credentials["betas"] = json!(self.api.request_betas());
                self.api.write_model_configuration(&mut credentials);
                let credentials = credentials.to_string();
                stream.write_all(credentials.as_bytes()).await?;
                stream.shutdown().await
            };
            tokio::time::timeout(Duration::from_secs(15), transmission)
                .await
                .map_err(|_| "Noa worker did not connect for credentials".to_string())?
                .map_err(|e| format!("cannot deliver worker credentials: {e}"))?;
            failure_stage = Some("Cannot confirm explorer completion");
            let mut wait = ctl()?;
            wait.args([
                "wait",
                &pane,
                "--for",
                "finished,error,exit",
                "--timeout",
                &WORKER_TIMEOUT.to_string(),
            ]);
            let wait = output(wait, "wait", WORKER_TIMEOUT + 5).await?;
            let stopped = response_lines(&wait)
                .find(|item| item["paneId"] == pane && item["reason"].is_string())
                .ok_or_else(|| format!("Noa worker {pane} missing wait outcome"))?;
            failure_stage = Some("Cannot read explorer result");
            let mut read = ctl()?;
            read.args(["result", &pane, "--max-bytes", "64000"]);
            let report = output(read, "result", 15).await;
            if report.is_ok() {
                failure_stage = None;
            }
            worker_result(&pane, &stopped, report)
        }
        .await;
        let report = result
            .as_deref()
            .map_err(|error| failure_stage.unwrap_or(error.as_str()));
        let post = timeline_post(&pane, &label, &task.task, report);
        if publish_post(&files, &post).await.is_err() {
            eprintln!(
                "Noa worker {pane}: timeline unavailable; use +ctl result {pane} to read the worker report."
            );
        }
        let mut close = ctl()?;
        close.args(["close", &pane]);
        if task.worktree {
            close.arg("--prune");
        }
        let closed = output(close, "close", 15).await.and_then(|output| {
            if task.worktree
                && let Some(item) =
                    response_lines(&output).find(|item| !item["worktree"]["kept"].is_null())
            {
                return Err(format!(
                    "Noa kept the worker worktree: {}",
                    item["worktree"]["kept"]
                ));
            }
            Ok(output)
        });
        match (result, closed) {
            (Ok(summary), Ok(_)) => Ok(summary),
            (Err(error), Ok(_)) => Err(error),
            (Ok(summary), Err(error)) => Ok(format!("{summary}\n\nWorker cleanup: {error}")),
            (Err(error), Err(close)) => Err(format!("{error}; {close}")),
        }
    }
}

fn worker_result(
    pane: &str,
    stopped: &Value,
    report: Result<String, String>,
) -> Result<String, String> {
    let reason = stopped["reason"].as_str().unwrap_or("unknown");
    if reason == "finished" || (reason == "exit" && stopped["exitCode"] == 0) {
        return report;
    }
    let code = stopped["exitCode"]
        .as_i64()
        .map(|code| format!(" ({code})"))
        .unwrap_or_default();
    let detail = report.unwrap_or_else(|error| error);
    Err(format!(
        "Noa worker {pane} stopped: {reason}{code}\n{detail}"
    ))
}

fn timeline_post(pane: &str, label: &str, task: &str, result: Result<&str, &str>) -> Value {
    let (outcome, report) = match result {
        Ok(report) => ("succeeded", report),
        Err(error) => ("failed", error),
    };
    let title = format!(
        "{} · {label}",
        task.trim()
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|ch| !ch.is_control())
            .take(80)
            .collect::<String>()
    );
    let mut body: String = report
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    let summary: String = body
        .trim()
        .chars()
        .take(400)
        .map(|ch| if ch.is_whitespace() { ' ' } else { ch })
        .collect();
    if body.len() > 30_000 {
        body.truncate(body.floor_char_boundary(30_000));
        body.push_str(&format!("\n\n… (+ctl result {pane})"));
    }
    json!({
        "schemaVersion": 1,
        "kind": "summary",
        "author": {"label": label, "role": "explorer"},
        "title": title,
        "summary": if summary.is_empty() { outcome } else { summary.as_str() },
        "bodyMarkdown": body,
        "outcome": outcome,
        "sourceRef": {"namespace": "manual", "sessionId": label, "eventId": format!("pane-{pane}")}
    })
}

async fn publish_post(files: &WorkerFiles, post: &Value) -> Result<(), String> {
    let path = files.timeline_post();
    std::fs::write(&path, post.to_string()).map_err(|error| error.to_string())?;
    let mut command = ctl()?;
    command.args(["timeline", "post", "--file"]).arg(path);
    output(command, "timeline post", 5).await.map(|_| ())
}

pub async fn credentials(path: &Path) -> Result<Api, String> {
    let read = async {
        let mut stream = UnixStream::connect(path)
            .await?
            .take(WORKER_CONFIGURATION_LIMIT + 1);
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await?;
        Ok::<_, std::io::Error>(bytes)
    };
    let bytes = tokio::time::timeout(Duration::from_secs(15), read)
        .await
        .map_err(|_| "worker credential transfer timed out".to_string())?
        .map_err(|e| format!("cannot receive worker credentials: {e}"))?;
    if bytes.len() as u64 > WORKER_CONFIGURATION_LIMIT {
        return Err("worker API configuration exceeded the size limit".into());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid worker credentials")?;
    let mut api = Api::new(String::new(), String::new());
    api.apply_gateway(GatewaySnapshot::decode(&value, None).map_err(|error| error.to_string())?);
    api.extra_body = match &value["extra_body"] {
        Value::Object(fields) => fields.clone(),
        Value::Null => Default::default(),
        _ => return Err("invalid worker extra body".into()),
    };
    api.betas = serde_json::from_value::<Option<Vec<String>>>(value["betas"].clone())
        .map_err(|_| "invalid worker betas")?
        .unwrap_or_default();
    api.read_model_configuration(&value)
        .map_err(|error| error.to_string())?;
    Ok(api)
}

fn ctl() -> Result<tokio::process::Command, String> {
    control_command()
        .map(tokio::process::Command::from)
        .ok_or_else(|| "Noa control requires NOA_BIN and NOA_SURFACE_ID".into())
}

async fn output(
    mut command: tokio::process::Command,
    action: &str,
    seconds: u64,
) -> Result<String, String> {
    command.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(seconds), command.output())
        .await
        .map_err(|_| format!("Noa {action} timed out"))?
        .map_err(|e| format!("Noa {action} failed: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Noa {action} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("Noa {action} returned invalid UTF-8"))
}

fn record(output: &str, key: &str) -> Result<String, String> {
    response_lines(output)
        .find_map(|line| line[key].as_str().map(str::to_owned))
        .ok_or_else(|| format!("Noa response missing {key}"))
}

fn response_lines(output: &str) -> impl Iterator<Item = Value> + '_ {
    output
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
}

struct Quiet;

impl Observer for Quiet {
    fn on_text(&mut self, _: &str) {}
    fn on_tool_call(&mut self, _: &str, _: &Value) {}
    fn on_tool_result(&mut self, _: &str, _: &ToolOutput) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_post_bounds_multibyte_and_escaped_text() {
        let post = timeline_post(
            "17",
            "explore-12-0",
            &"調査".repeat(100),
            Ok(&format!("{}{}", "\"".repeat(29999), "結果".repeat(500))),
        );
        assert!(post["title"].as_str().unwrap().chars().count() <= 120);
        assert_eq!(post["summary"].as_str().unwrap().chars().count(), 400);
        let body = post["bodyMarkdown"].as_str().unwrap();
        assert!(body.len() <= 32 * 1024);
        assert!(body.ends_with("(+ctl result 17)"));
        assert!(post.to_string().len() <= 64 * 1024);
    }
}
