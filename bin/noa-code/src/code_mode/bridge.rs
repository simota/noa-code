use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use noa_code_agent::{
    Interrupt, ToolInterceptor, ToolInvocation, ToolPreparation, ToolRun, ToolRunMetadata,
    with_tool_use_id,
};
use noa_code_core::{Tool, ToolContext, ToolDisposition, ToolSpec};
use noa_code_tools::PermissionClock;
use serde_json::{Value, json};

use super::ReplTool;
use crate::js_sandbox::HostBridge;
use crate::sdk_hooks;

static REPL_CALL_IDS: AtomicU64 = AtomicU64::new(0);

pub(super) struct ReplBridge {
    tool: ReplTool,
    cwd: PathBuf,
    tools_used: Mutex<Vec<String>>,
    refused_calls: Mutex<Vec<Value>>,
    interrupt: Interrupt,
    parent: Option<Interrupt>,
    prompts: Arc<PermissionClock>,
    prompts_pause_deadline: bool,
    serial: tokio::sync::Mutex<()>,
}

impl ReplBridge {
    pub(super) fn new(
        tool: ReplTool,
        cwd: PathBuf,
        interrupt: Interrupt,
        parent: Option<Interrupt>,
        prompts: Arc<PermissionClock>,
        prompts_pause_deadline: bool,
    ) -> Self {
        Self {
            tool,
            cwd,
            tools_used: Mutex::new(Vec::new()),
            refused_calls: Mutex::new(Vec::new()),
            interrupt,
            parent,
            prompts,
            prompts_pause_deadline,
            serial: tokio::sync::Mutex::new(()),
        }
    }

    pub(super) fn usage(&self) -> (Vec<String>, Vec<Value>) {
        let tools_used = self.tools_used.lock().expect("repl tools_used").clone();
        let refused_calls = self.refused_calls.lock().expect("repl refused").clone();
        (tools_used, refused_calls)
    }

    fn stopped(&self) -> bool {
        self.interrupt.requested() || self.parent.as_ref().is_some_and(Interrupt::requested)
    }

    fn record_tool_used(&self, name: &str) {
        let display = canonical_tool_display_name(name);
        let mut used = self.tools_used.lock().expect("repl tools_used");
        if !used.iter().any(|existing| existing == &display) {
            used.push(display);
        }
    }

    fn record_refused(&self, name: &str, input: &Value, reason: &str) {
        self.refused_calls
            .lock()
            .expect("repl refused")
            .push(json!({
                "tool": canonical_tool_display_name(name),
                "input": input,
                "reason": reason,
            }));
    }

    async fn invoke_session_tool(
        &self,
        tool_name: &str,
        input: Value,
    ) -> Result<(String, bool), String> {
        if self.stopped() {
            return Err("Code execution was stopped.".into());
        }
        let Some(target) = self.tool.find_tool(tool_name) else {
            return Err(format!(
                "Tool `{tool_name}` is not available in this session."
            ));
        };
        if !target.available() {
            return Err("Tool unavailable under the active permission mode.".into());
        }
        let _serial = if target.requires_serial_execution() {
            Some(self.serial.lock().await)
        } else {
            None
        };
        if self.stopped() {
            return Err("Code execution was stopped.".into());
        }
        let spec = target.spec();
        let seq = REPL_CALL_IDS.fetch_add(1, Ordering::Relaxed) + 1;
        let call_id = format!("repl_{seq}");
        let hooks = sdk_hooks::active_tool_hooks();
        let interceptor = hooks.as_ref().map(|hooks| hooks as &dyn ToolInterceptor);
        let mut input = input;
        let mut preparation = ToolPreparation::default();
        if let Some(interceptor) = interceptor {
            preparation = interceptor
                .prepare(invocation(&call_id, &spec, &input), Some(&self.interrupt))
                .await;
            if let Some(rewritten) = preparation.input.take() {
                input = rewritten;
            }
        }
        if let Some(rejection) = preparation.rejection.clone() {
            self.record_refused(&spec.name, &input, &rejection);
            if preparation.interrupt_turn {
                self.interrupt.request();
            }
            return Err(rejection);
        }

        self.record_tool_used(&spec.name);
        let cx = ToolContext {
            cwd: self.cwd.clone(),
        };
        let started = Instant::now();
        let run: ToolRun<'_> = Box::pin(async { (target.run(input.clone(), &cx).await, None) });
        let (mut output, _, metadata) = with_tool_use_id(&call_id, async {
            match interceptor {
                Some(interceptor) => {
                    interceptor
                        .run(
                            invocation(&call_id, &spec, &input),
                            &preparation,
                            Some(&self.interrupt),
                            run,
                        )
                        .await
                }
                None => {
                    let (output, path) = run.await;
                    (output, path, ToolRunMetadata::default())
                }
            }
        })
        .await;
        if metadata.interrupt_turn {
            self.interrupt.request();
        }
        if let Some(interceptor) = interceptor
            && matches!(output.disposition, ToolDisposition::Completed(_))
            && !self.stopped()
        {
            let feedback = interceptor
                .complete(
                    invocation(
                        &call_id,
                        &spec,
                        metadata.updated_input.as_ref().unwrap_or(&input),
                    ),
                    &output,
                    started
                        .elapsed()
                        .saturating_sub(metadata.permission_duration),
                    Some(&self.interrupt),
                )
                .await;
            if let Some(replacement) = feedback.replacement {
                output.content = replacement;
            }
            if feedback.stop_after.is_some() {
                self.interrupt.request();
            }
        }
        if matches!(output.disposition, ToolDisposition::Rejected) {
            self.record_refused(&spec.name, &input, &output.content);
            return Err(output.content);
        }
        Ok((output.content, output.is_error))
    }
}

impl ReplBridge {
    async fn run_bash(&self, payload: &Value) -> Result<Value, String> {
        let raw_cmd = payload
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| "bash requires a command string.".to_owned())?;
        let cwd_opt = payload
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let nothrow = payload
            .get("nothrow")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let command = match cwd_opt {
            Some(dir) => format!("cd {} && {raw_cmd}", shell_escape_single(dir)),
            None => raw_cmd.to_owned(),
        };
        let (text, is_error) = self
            .invoke_session_tool("bash", json!({ "command": command }))
            .await?;
        let (exit_code, stdout, stderr) = parse_bash_output(&text);
        if (is_error || exit_code != 0) && !nothrow {
            return Err(format!(
                "Command exited with code {exit_code}: {}",
                if !stderr.is_empty() { stderr } else { stdout }
            ));
        }
        Ok(json!({
            "exitCode": exit_code,
            "stdout": stdout,
            "stderr": stderr,
        }))
    }
}

impl HostBridge for ReplBridge {
    fn paused(&self) -> Duration {
        if self.prompts_pause_deadline {
            self.prompts.waited()
        } else {
            Duration::ZERO
        }
    }

    fn call(
        &self,
        op: String,
        payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
        Box::pin(async move {
            match op.as_str() {
                "bash" => self.run_bash(&payload).await,
                "read" | "edit" | "write" | "grep" | "glob" => {
                    let normalized = normalize_tool_input(&op, payload);
                    text_result(self.invoke_session_tool(&op, normalized).await?)
                }
                "tool" => {
                    let name = payload
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "tool() requires a tool name.".to_owned())?;
                    let input = payload.get("input").cloned().unwrap_or_else(|| json!({}));
                    text_result(self.invoke_session_tool(name, input).await?)
                }
                other => Err(format!("Unknown Code Mode operation `{other}`.")),
            }
        })
    }
}

fn normalize_tool_input(op: &str, mut payload: Value) -> Value {
    if let Value::Object(ref mut map) = payload {
        if let Some(file_path) = map.remove("file_path") {
            map.entry("path").or_insert(file_path);
        }
        if op == "edit" {
            if let Some(old_str) = map.remove("old_string") {
                map.entry("old").or_insert(old_str);
            }
            if let Some(new_str) = map.remove("new_string") {
                map.entry("new").or_insert(new_str);
            }
        }
    }
    payload
}

fn canonical_tool_display_name(name: &str) -> String {
    match name {
        "bash" => "Bash".into(),
        "read" => "Read".into(),
        "edit" => "Edit".into(),
        "write" => "Write".into(),
        "grep" => "Grep".into(),
        "glob" => "Glob".into(),
        other => other.to_owned(),
    }
}

fn shell_escape_single(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn parse_bash_output(text: &str) -> (i64, String, String) {
    if let Some(rest) = text.strip_prefix("exit: ")
        && let Some((code_str, body)) = rest.split_once('\n')
        && let Ok(code) = code_str.trim().parse::<i64>()
    {
        return (code, body.to_owned(), String::new());
    }
    (0, text.to_owned(), String::new())
}

fn invocation<'a>(id: &'a str, spec: &'a ToolSpec, input: &'a Value) -> ToolInvocation<'a> {
    ToolInvocation {
        id,
        spec,
        input,
        batch_size: 1,
    }
}

fn text_result((text, is_error): (String, bool)) -> Result<Value, String> {
    if is_error {
        Err(text)
    } else {
        Ok(Value::String(text))
    }
}
