mod code_mode;
mod host_calls;
mod limits;
mod worker_process;
mod workflow;

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use super::supervisor::message_too_long;
use super::*;

struct RecordingBridge {
    calls: Mutex<Vec<(String, Value)>>,
    notices: Mutex<Vec<(String, Value)>>,
}

impl RecordingBridge {
    fn new() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            notices: Mutex::new(Vec::new()),
        }
    }
}

impl HostBridge for RecordingBridge {
    fn call(
        &self,
        op: String,
        payload: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + '_>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((op.clone(), payload.clone()));
            match op.as_str() {
                "agent" => {
                    let prompt = payload["prompt"].as_str().unwrap_or("");
                    if prompt.contains("FAIL") {
                        return Err("agent failed".into());
                    }
                    Ok(json!({ "reply": format!("ok:{prompt}") }))
                }
                "bash" => {
                    let cmd = payload["command"].as_str().unwrap_or("");
                    let cwd = payload["cwd"].as_str().unwrap_or("");
                    Ok(json!({
                        "exitCode": 0,
                        "stdout": format!("ran:{cwd}:{cmd}\n"),
                        "stderr": ""
                    }))
                }
                "edit" => Ok(json!({ "updated": payload["path"] })),
                _ => Ok(json!({ "op": op, "payload": payload })),
            }
        })
    }

    fn notify(&self, op: &str, payload: Value) {
        self.notices.lock().unwrap().push((op.to_owned(), payload));
    }
}

fn meta() -> WorkflowMeta {
    WorkflowMeta {
        name: "limits".into(),
        description: "limit checks".into(),
        phases: Vec::new(),
    }
}

async fn workflow(body: &str, limits: SandboxLimits) -> Result<Value, String> {
    run_workflow_script(
        body,
        &meta(),
        None,
        Arc::new(RecordingBridge::new()),
        None,
        limits,
    )
    .await
}

fn short(timeout_ms: u64) -> SandboxLimits {
    SandboxLimits {
        timeout: Some(Duration::from_millis(timeout_ms)),
        ..SandboxLimits::default()
    }
}
