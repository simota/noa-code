use std::collections::VecDeque;
use std::future::Future;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::settings::LaunchMode;

mod agent;
mod findings;
mod skill;
mod tools;

const REQUEST_BYTES: usize = 2 * 1024 * 1024;
const RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const PENDING_LIMIT: usize = 16;
const PROTOCOLS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub(super) async fn run(
    cwd: PathBuf,
    mode: LaunchMode,
    managed_dir: &Path,
    debug: bool,
    verbose: bool,
) -> Result<(), String> {
    let workspace = tools::Workspace::load(cwd, mode, managed_dir)?;
    if debug {
        eprintln!("MCP server ready on standard input and output");
    }
    let result = run_tool_server(
        || workspace.list(),
        |params| workspace.invoke(params),
        verbose,
    )
    .await;
    workspace.shutdown().await;
    if debug {
        eprintln!("MCP server stopped");
    }
    result
}

pub(crate) async fn run_tool_server<F>(
    list: impl Fn() -> Vec<Value>,
    invoke: impl Fn(Value) -> F,
    verbose: bool,
) -> Result<(), String>
where
    F: Future<Output = Result<Value, (i32, &'static str)>> + Send,
{
    let (sender, input) = mpsc::channel(PENDING_LIMIT);
    std::thread::Builder::new()
        .name("mcp-stdin".into())
        .spawn(move || receive(io::stdin().lock(), sender))
        .map_err(|error| format!("Cannot read MCP input: {error}"))?;
    match serve(list, invoke, input, verbose).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(format!("MCP stdio error: {error}")),
    }
}

enum Frame {
    Message(Value),
    InvalidJson,
    Oversized,
}

fn receive(mut input: impl BufRead, sender: mpsc::Sender<io::Result<Frame>>) {
    loop {
        let mut bytes = Vec::new();
        let result = match input
            .by_ref()
            .take(REQUEST_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)
        {
            Ok(0) => break,
            Ok(_) if bytes.len() > REQUEST_BYTES => {
                let _ = sender.blocking_send(Ok(Frame::Oversized));
                break;
            }
            Ok(_) => Ok(serde_json::from_slice(&bytes).map_or(Frame::InvalidJson, Frame::Message)),
            Err(error) => {
                let _ = sender.blocking_send(Err(error));
                break;
            }
        };
        if sender.blocking_send(result).is_err() {
            break;
        }
    }
}

#[derive(Default)]
enum Phase {
    #[default]
    Initializing,
    WaitingForClient,
    Ready,
}

struct Call {
    id: Value,
    params: Value,
}

type Work<'a> = Pin<Box<dyn Future<Output = Result<Value, (i32, &'static str)>> + Send + 'a>>;

struct Running<'a> {
    id: Value,
    work: Work<'a>,
}

async fn serve<F>(
    list: impl Fn() -> Vec<Value>,
    invoke: impl Fn(Value) -> F,
    mut input: mpsc::Receiver<io::Result<Frame>>,
    verbose: bool,
) -> io::Result<()>
where
    F: Future<Output = Result<Value, (i32, &'static str)>> + Send,
{
    let mut phase = Phase::default();
    let mut pending = VecDeque::<Call>::new();
    let mut active: Option<Running<'_>> = None;
    loop {
        if active.is_none()
            && let Some(call) = pending.pop_front()
        {
            active = Some(Running {
                id: call.id,
                work: Box::pin(invoke(call.params)),
            });
        }
        let frame = tokio::select! {
            biased;
            result = async { active.as_mut().expect("running MCP call").work.as_mut().await },
                if active.is_some() =>
            {
                let id = active.take().expect("completed MCP call").id;
                let reply = match result {
                    Ok(result) => success(&id, result),
                    Err((code, message)) => error(&id, code, message),
                };
                send(reply)?;
                continue;
            }
            frame = input.recv() => frame,
        };
        let Some(frame) = frame else { return Ok(()) };
        let mut frame = match frame? {
            Frame::Message(frame) => frame,
            Frame::InvalidJson => {
                send(error(&Value::Null, -32700, "Invalid JSON"))?;
                continue;
            }
            Frame::Oversized => {
                send(error(&Value::Null, -32700, "MCP request exceeds 2 MiB"))?;
                return Ok(());
            }
        };
        let method = frame["method"].as_str();
        let id = frame.get("id").cloned();
        if frame["jsonrpc"] != "2.0"
            || method.is_none_or(str::is_empty)
            || id.as_ref().is_some_and(|id| !valid_id(id))
        {
            let id = id
                .as_ref()
                .filter(|id| valid_id(id))
                .unwrap_or(&Value::Null);
            send(error(id, -32600, "Invalid JSON-RPC request"))?;
            continue;
        }
        let method = method.expect("validated MCP method");
        if id.is_none() {
            match method {
                "notifications/initialized" if matches!(phase, Phase::WaitingForClient) => {
                    phase = Phase::Ready;
                }
                "notifications/cancelled" => {
                    let cancelled = &frame["params"]["requestId"];
                    if active.as_ref().is_some_and(|job| job.id == *cancelled) {
                        active = None;
                    }
                    pending.retain(|call| call.id != *cancelled);
                }
                _ => {}
            }
            continue;
        }
        let id = id.expect("MCP request ID");
        let reply = match method {
            "initialize" if matches!(phase, Phase::Initializing) => {
                let Some(version) = frame["params"]["protocolVersion"].as_str() else {
                    send(error(&id, -32602, "Expected a protocol version"))?;
                    continue;
                };
                let version = PROTOCOLS
                    .iter()
                    .copied()
                    .find(|supported| *supported == version)
                    .unwrap_or(PROTOCOLS[0]);
                phase = Phase::WaitingForClient;
                success(
                    &id,
                    json!({
                        "protocolVersion": version,
                        "capabilities":{"tools":{}},
                        "serverInfo":{"name":"noa-code","version":env!("CARGO_PKG_VERSION")},
                    }),
                )
            }
            "initialize" => error(&id, -32600, "MCP has already been initialized"),
            "ping" => success(&id, json!({})),
            "tools/list" | "tools/call" if !matches!(phase, Phase::Ready) => {
                error(&id, -32000, "MCP is not initialized")
            }
            "tools/list" => {
                if verbose {
                    eprintln!("MCP tools/list");
                }
                if frame["params"].get("cursor").is_some() {
                    error(&id, -32602, "Invalid tool list cursor")
                } else {
                    success(&id, json!({"tools":list()}))
                }
            }
            "tools/call" => {
                if active.as_ref().is_some_and(|job| job.id == id)
                    || pending.iter().any(|call| call.id == id)
                {
                    error(&Value::Null, -32600, "Duplicate in-progress MCP request ID")
                } else if pending.len() >= PENDING_LIMIT {
                    error(&id, -32000, "Too many pending MCP calls")
                } else {
                    if verbose {
                        eprintln!("MCP tools/call");
                    }
                    pending.push_back(Call {
                        id,
                        params: frame["params"].take(),
                    });
                    continue;
                }
            }
            _ => error(&id, -32601, "MCP method not found"),
        };
        send(reply)?;
    }
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

fn success(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn send(response: Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&response)?;
    if bytes.len() >= RESPONSE_BYTES {
        bytes = serde_json::to_vec(&error(
            &response["id"],
            -32603,
            "MCP response exceeds 16 MiB",
        ))?;
    }
    let mut stdout = io::stdout().lock();
    bytes.push(b'\n');
    stdout.write_all(&bytes)?;
    stdout.flush()
}
