use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use noa_code_agent::Interrupt;
use noa_code_core::{Tool, ToolContext, ToolDisposition, ToolOutput, ToolSpec};
use noa_code_tools::hooks::{ShellOutput, with_shell_directory, with_shell_output};
use noa_code_tools::{Bash, PreparedBash};
use serde_json::json;

use super::directory::ForegroundDirectory;
use super::{Capture, ProxySettings};
use crate::background_tasks::Tasks;

pub(crate) struct Monitor {
    pub(crate) bash: Bash,
    pub(crate) tasks: Tasks,
    pub(crate) max_ms: u64,
    pub(crate) proxy: ProxySettings,
    pub(crate) policy: crate::settings::managed::PluginPolicy,
}

#[noa_code_core::async_trait]
impl Tool for Monitor {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Monitor".into(),
            description: "Run a background command or watch a WebSocket. Receive stdout lines or WebSocket messages as events and stop the watch with TaskStop.".into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "command":{"type":"string"},
                    "ws":{
                        "type":"object",
                        "properties":{
                            "url":{"type":"string"},
                            "protocols":{"type":"array","items":{"type":"string"},"uniqueItems":true}
                        },
                        "required":["url"],"additionalProperties":false
                    },
                    "description":{"type":"string"},
                    "timeout_ms":{"type":"integer","minimum":1,"maximum":3_600_000,"default":300_000}
                },
                "required":["description"],
                "oneOf":[{"required":["command"]},{"required":["ws"]}],
                "additionalProperties":false
            }),
        }
    }

    fn available(&self) -> bool {
        self.bash.monitor_available()
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    fn interruptible(&self) -> bool {
        true
    }

    async fn run(&self, input: serde_json::Value, context: &ToolContext) -> ToolOutput {
        if input.get("ws").is_some() {
            return self.run_socket(input).await;
        }
        let (prepared, description) =
            match self.bash.prepare_monitor(input, self.max_ms, context).await {
                Ok(command) => command,
                Err(error) => return error,
            };
        let timeout = prepared.timeout();
        match start_command_monitor(&self.tasks, prepared, description, Some(timeout), context) {
            Ok((task_id, path)) => Self::started(task_id, path, timeout),
            Err(error) => ToolOutput::error(format!("Cannot prepare monitor output: {error}")),
        }
    }
}

pub(super) fn start_command_monitor(
    tasks: &Tasks,
    prepared: PreparedBash,
    description: String,
    timeout: Option<Duration>,
    context: &ToolContext,
) -> io::Result<(String, PathBuf)> {
    let capture = Arc::new(Capture::new()?);
    let interrupt = Interrupt::default();
    let backgrounded = Arc::new(AtomicBool::new(true));
    let directory = ForegroundDirectory::current_shell(&backgrounded);
    let lines = Arc::new(Mutex::new(MonitorLines::default()));
    let output = {
        let (capture, lines, tasks) = (capture.clone(), lines.clone(), tasks.clone());
        ShellOutput::new(
            move |chunk| {
                capture.write(chunk)?;
                lines
                    .lock()
                    .expect("monitor output")
                    .push(chunk, |line| tasks.monitor_line(&capture.id, line));
                Ok(())
            },
            backgrounded,
        )
        .stdout_only()
    };
    let id = capture.id.clone();
    let context = ToolContext {
        cwd: context.cwd.clone(),
    };
    let work = {
        let (interrupt, tasks) = (interrupt.clone(), tasks.clone());
        async move {
            let duration = timeout.unwrap_or(Duration::MAX);
            let work = with_shell_directory(
                directory,
                with_shell_output(output, Box::pin(prepared.run_monitor(&context, duration))),
            );
            let result = interrupt.until(tokio::time::timeout(duration, work)).await;
            lines
                .lock()
                .expect("monitor output")
                .finish(|line| tasks.monitor_line(&id, line));
            match result {
                None => ToolOutput::error("Monitor stopped."),
                Some(Err(_)) => Monitor::deadline_reached(),
                Some(Ok(output)) if !output.is_error => ToolOutput::ok("Monitor command exited."),
                Some(Ok(mut output)) => {
                    if let ToolDisposition::Completed(Some(response)) = &output.disposition {
                        let summary = output.content.lines().next().unwrap_or_default();
                        let stderr = response["stderr"].as_str().unwrap_or_default();
                        output.content = if stderr.is_empty() {
                            summary.to_owned()
                        } else {
                            format!("{summary}\n{stderr}")
                        };
                    }
                    output
                }
            }
        }
    };
    Ok(register_monitor(
        tasks,
        &capture,
        description,
        interrupt,
        timeout.is_none(),
        work,
    ))
}

fn register_monitor(
    tasks: &Tasks,
    capture: &Capture,
    description: String,
    interrupt: Interrupt,
    session_owned: bool,
    work: impl std::future::Future<Output = ToolOutput> + Send + 'static,
) -> (String, PathBuf) {
    let task_id = capture.id.clone();
    let path = capture.path.clone();
    capture.keep.store(true, Ordering::Release);
    if session_owned {
        tasks.adopt_session_monitor(task_id.clone(), description, interrupt, path.clone(), work);
    } else {
        tasks.adopt_monitor(task_id.clone(), description, interrupt, path.clone(), work);
    }
    (task_id, path)
}

impl Monitor {
    pub(super) fn start(
        &self,
        capture: &Capture,
        description: String,
        timeout: Duration,
        interrupt: Interrupt,
        work: impl std::future::Future<Output = ToolOutput> + Send + 'static,
    ) -> ToolOutput {
        let (task_id, path) =
            register_monitor(&self.tasks, capture, description, interrupt, false, work);
        Self::started(task_id, path, timeout)
    }

    pub(super) fn started(task_id: String, path: PathBuf, timeout: Duration) -> ToolOutput {
        let millis = timeout.as_millis() as u64;
        ToolOutput::ok(format!(
            "Monitor started.\nTask ID: {task_id}\nTimeout: {millis} ms\nOutput file: {}",
            path.display()
        ))
        .with_response(json!({"taskId":task_id,"timeoutMs":millis}))
    }

    pub(super) fn deadline_reached() -> ToolOutput {
        ToolOutput::error("Monitor reached its deadline.")
            .with_response(json!({"backgroundTimedOut":true}))
    }
}

#[derive(Default)]
pub(super) struct MonitorLines {
    pending: String,
    truncated: bool,
}

impl MonitorLines {
    const LIMIT: usize = 2048;

    pub(super) fn push(&mut self, text: &str, mut deliver: impl FnMut(&str)) {
        for part in text.split_inclusive('\n') {
            let complete = part.ends_with('\n');
            let part = part.strip_suffix('\n').unwrap_or(part);
            if !self.truncated {
                let end = part.floor_char_boundary(
                    Self::LIMIT
                        .saturating_sub(self.pending.len())
                        .min(part.len()),
                );
                self.pending.push_str(&part[..end]);
                self.truncated = end < part.len();
            }
            if complete {
                self.deliver(&mut deliver);
            }
        }
    }

    pub(super) fn finish(&mut self, mut deliver: impl FnMut(&str)) {
        if !self.pending.is_empty() {
            self.deliver(&mut deliver);
        }
    }

    fn deliver(&mut self, deliver: &mut impl FnMut(&str)) {
        if self.truncated {
            self.pending.push('…');
        }
        deliver(self.pending.strip_suffix('\r').unwrap_or(&self.pending));
        self.pending.clear();
        self.truncated = false;
    }
}
