use std::collections::VecDeque;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use noa_code_agent::Interrupt;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[cfg(target_os = "linux")]
use super::process_limits::die_with_parent;
use super::process_limits::{RLIMIT_CPU, SIGXCPU, set_resource_limit};
use super::{HostBridge, INTERRUPTED, Reply, SandboxLimits, TIMED_OUT, WORKER_ARG};

const STDERR_CAPTURE: usize = 64 * 1024;
const MESSAGE_LIMIT: usize = 16 << 20;
const UNREAD_REPLY_BYTES: usize = 64 << 20;

struct HostCall {
    id: u64,
    op: String,
    payload: Value,
}

pub(super) struct Finished {
    pub(super) outcome: Result<Value, String>,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(target_os = "linux")]
fn worker_program() -> io::Result<PathBuf> {
    Ok(PathBuf::from("/proc/self/exe"))
}

#[cfg(not(target_os = "linux"))]
fn worker_program() -> io::Result<PathBuf> {
    std::env::current_exe()
}

pub(super) fn worker_command(limits: SandboxLimits) -> io::Result<tokio::process::Command> {
    let mut command = tokio::process::Command::new(worker_program()?);
    command
        .arg(WORKER_ARG)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(zone) = std::env::var_os("TZ") {
        command.env("TZ", zone);
    }
    #[cfg(test)]
    command.env(super::WORKER_ENV, "1");
    let cpu_seconds = limits
        .timeout
        .map(|timeout| timeout.as_secs().saturating_add(1));
    #[cfg(target_os = "linux")]
    let parent = i32::try_from(std::process::id()).unwrap_or(i32::MAX);
    unsafe {
        command.pre_exec(move || {
            #[cfg(target_os = "linux")]
            die_with_parent(parent)?;
            if let Some(seconds) = cpu_seconds {
                set_resource_limit(RLIMIT_CPU, seconds, seconds.saturating_add(1))?;
            }
            Ok(())
        });
    }
    Ok(command)
}

fn worker_failure(status: io::Result<ExitStatus>, stderr: &str, limits: SandboxLimits) -> String {
    if stderr.contains("memory allocation of") {
        return format!(
            "JavaScript execution exceeded the memory limit of {} MiB.",
            limits.memory_limit >> 20
        );
    }
    match status {
        Ok(status) if status.signal() == Some(SIGXCPU) => TIMED_OUT.into(),
        Ok(status) => format!(
            "JavaScript sandbox worker failed ({status}): {}",
            stderr.trim()
        ),
        Err(error) => format!("JavaScript sandbox worker failed: {error}"),
    }
}

async fn capture(mut stream: tokio::process::ChildStderr) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let room = STDERR_CAPTURE.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

enum FromWorker {
    Line(Vec<u8>),
    TooLong,
    Closed,
}

async fn read_worker_lines(
    stdout: tokio::process::ChildStdout,
    lines: tokio::sync::mpsc::Sender<FromWorker>,
) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let limit = u64::try_from(MESSAGE_LIMIT).unwrap_or(u64::MAX) + 1;
        let read = (&mut reader).take(limit).read_until(b'\n', &mut line).await;
        let message = match read {
            Ok(0) | Err(_) => FromWorker::Closed,
            Ok(_) if line.len() > MESSAGE_LIMIT => FromWorker::TooLong,
            Ok(_) => FromWorker::Line(line),
        };
        let last = !matches!(message, FromWorker::Line(_));
        if lines.send(message).await.is_err() || last {
            return;
        }
    }
}

pub(super) fn message_too_long(direction: &str) -> String {
    format!(
        "{direction} exceeded the {} MiB message limit of the JavaScript sandbox.",
        MESSAGE_LIMIT >> 20
    )
}

fn start_message(mut start: Value, limits: SandboxLimits) -> String {
    start["memory_limit"] = json!(limits.memory_limit);
    start["loop_iteration_limit"] = json!(limits.loop_iteration_limit);
    start["recursion_limit"] = json!(limits.recursion_limit);
    start["max_in_flight"] = json!(limits.max_concurrent_calls);
    json!({ "start": start }).to_string()
}

async fn write_worker_lines(
    mut stdin: tokio::process::ChildStdin,
    mut queued: tokio::sync::mpsc::UnboundedReceiver<String>,
    written: Arc<AtomicUsize>,
) {
    while let Some(mut line) = queued.recv().await {
        let size = line.len();
        line.push('\n');
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            break;
        }
        written.fetch_sub(size, Ordering::AcqRel);
    }
}

fn host_call(message: &Value) -> Option<HostCall> {
    Some(HostCall {
        id: message["call"].as_u64()?,
        op: message["op"].as_str().unwrap_or_default().to_owned(),
        payload: message["payload"].clone(),
    })
}

fn finished(message: &Value, done: &Value) -> Finished {
    let outcome = match done.get("error").and_then(Value::as_str) {
        Some(error) => Err(error.to_owned()),
        None => Ok(done["ok"].clone()),
    };
    Finished {
        outcome,
        stdout: message["stdout"].as_str().unwrap_or_default().to_owned(),
        stderr: message["stderr"].as_str().unwrap_or_default().to_owned(),
    }
}

fn reply_line(id: u64, result: Result<Value, String>) -> String {
    match result {
        Ok(value) => json!({ "reply": id, "ok": value }),
        Err(error) => json!({ "reply": id, "error": error }),
    }
    .to_string()
}

pub(super) async fn run_sandboxed(
    bridge: Arc<dyn HostBridge>,
    interrupts: Vec<Interrupt>,
    limits: SandboxLimits,
    start: Value,
) -> Result<Finished, String> {
    let start = start_message(start, limits);
    if start.len() > MESSAGE_LIMIT {
        return Err(message_too_long("The script"));
    }
    let mut child = worker_command(limits)
        .and_then(|mut command| command.spawn())
        .map_err(|error| format!("Cannot start the JavaScript sandbox: {error}"))?;
    let stdin = child.stdin.take().expect("piped sandbox stdin");
    let (line_sender, mut from_worker) = tokio::sync::mpsc::channel(4);
    let _reader = AbortOnDrop(tokio::spawn(read_worker_lines(
        child.stdout.take().expect("piped sandbox stdout"),
        line_sender,
    )));
    let stderr = tokio::spawn(capture(child.stderr.take().expect("piped sandbox stderr")));
    let unread = Arc::new(AtomicUsize::new(start.len()));
    let written = unread.clone();
    let (outgoing, queued) = tokio::sync::mpsc::unbounded_channel::<String>();
    let _writer = AbortOnDrop(tokio::spawn(write_worker_lines(stdin, queued, written)));
    let _ = outgoing.send(start);

    let bridge = &*bridge;
    let capacity = limits.max_concurrent_calls.max(1);
    let begin = |call: HostCall| -> BoxFuture<'_, Reply> {
        Box::pin(async move { (call.id, bridge.call(call.op, call.payload).await) })
    };
    let mut running = FuturesUnordered::new();
    let mut waiting = VecDeque::new();
    let started = Instant::now();
    let mut ticker = tokio::time::interval(Duration::from_millis(25));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let stopped = loop {
        tokio::select! {
            message = from_worker.recv() => {
                let line = match message {
                    Some(FromWorker::Line(line)) => line,
                    Some(FromWorker::TooLong) => break message_too_long("A message from the script"),
                    Some(FromWorker::Closed) | None => {
                        let status = child.wait().await;
                        let stderr = stderr.await.unwrap_or_default();
                        return Err(worker_failure(status, &stderr, limits));
                    }
                };
                let Ok(message) = serde_json::from_slice::<Value>(&line) else {
                    continue;
                };
                if let Some(call) = host_call(&message) {
                    if running.len() < capacity {
                        running.push(begin(call));
                    } else {
                        waiting.push_back(call);
                    }
                } else if let Some(op) = message["notify"].as_str() {
                    bridge.notify(op, message["payload"].clone());
                } else if let Some(done) = message.get("done") {
                    let finished = finished(&message, done);
                    let _ = child.wait().await;
                    return Ok(finished);
                }
            }
            Some((id, result)) = running.next(),
                if !running.is_empty() && unread.load(Ordering::Acquire) < UNREAD_REPLY_BYTES =>
            {
                let reply = reply_line(id, result);
                if reply.len() > MESSAGE_LIMIT {
                    break message_too_long("A tool result");
                }
                unread.fetch_add(reply.len(), Ordering::AcqRel);
                let _ = outgoing.send(reply);
                if let Some(call) = waiting.pop_front() {
                    running.push(begin(call));
                }
            }
            _ = ticker.tick() => {
                if interrupts.iter().any(Interrupt::requested) {
                    break INTERRUPTED.to_owned();
                }
                if limits
                    .timeout
                    .is_some_and(|timeout| started.elapsed() >= timeout + bridge.paused())
                {
                    break TIMED_OUT.to_owned();
                }
            }
        }
    };
    let _ = child.start_kill();
    let _ = child.wait().await;
    Err(stopped)
}
