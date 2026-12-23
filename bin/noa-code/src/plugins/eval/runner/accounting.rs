use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};

use crate::model_diagnostics::{LogLevel, ModelDiagnostics};

pub(super) struct Budget {
    pub(super) spent: Mutex<f64>,
    pub(super) limit: Option<f64>,
}

#[derive(Clone, Copy)]
pub(super) struct RunLabel<'a> {
    pub(super) case: &'a str,
    pub(super) with: bool,
    pub(super) number: usize,
    pub(super) total: usize,
}

impl RunLabel<'_> {
    pub(super) fn arm(self) -> &'static str {
        if self.with { "with" } else { "without" }
    }
}

pub(super) struct RunAccounting<'a> {
    pub(super) label: RunLabel<'a>,
    pub(super) candidate: Mutex<CallStats>,
    pub(super) judge: Mutex<CallStats>,
}

pub(super) enum CallRole {
    Candidate,
    Judge,
}

pub(super) struct ModelOutput {
    pub(super) stream: BufReader<tokio::process::ChildStdout>,
    pub(super) bytes: Vec<u8>,
    pub(super) frame_start: usize,
}

impl ModelOutput {
    pub(super) async fn read(
        &mut self,
        diagnostics: Option<&ModelDiagnostics>,
        label: RunLabel<'_>,
        role: &CallRole,
    ) -> io::Result<()> {
        let Some(log) = diagnostics.filter(|log| log.logs(LogLevel::Debug, "eval")) else {
            return self.stream.read_to_end(&mut self.bytes).await.map(|_| ());
        };
        while self.stream.read_until(b'\n', &mut self.bytes).await? != 0 {
            let frame = &self.bytes[self.frame_start..];
            self.frame_start = self.bytes.len();
            if let Ok(message) = serde_json::from_slice::<Value>(frame)
                && let Some(event @ ("system" | "assistant" | "user" | "result" | "stream_event")) =
                    message["type"].as_str()
            {
                log.log(LogLevel::Debug, "eval", || {
                    let role = match role {
                        CallRole::Candidate => "candidate",
                        CallRole::Judge => "judge",
                    };
                    format!(
                        "case={:?} arm={} run={} role={role} event={event}",
                        label.case,
                        label.arm(),
                        label.number
                    )
                });
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct CallStats {
    pub(super) turns: u64,
    pub(super) cost: f64,
    pub(super) trace_path: Option<PathBuf>,
}

#[derive(Default)]
pub(super) struct RunMetrics {
    pub(super) started_at: Option<String>,
    pub(super) duration: Duration,
    pub(super) candidate: CallStats,
    pub(super) judge_cost: f64,
}

impl Budget {
    pub(super) fn spent(&self) -> f64 {
        *self.spent.lock().expect("eval cost")
    }
    pub(super) fn add(&self, value: f64) {
        *self.spent.lock().expect("eval cost") += value;
    }
    pub(super) fn hit(&self) -> bool {
        self.limit.is_some_and(|limit| self.spent() >= limit)
    }
}

pub(super) fn estimated_cost(rows: &[Value]) -> f64 {
    let spend = crate::usage_view::Spend::default();
    for row in rows.iter().filter(|row| row["type"] == "assistant") {
        let message = &row["message"];
        let usage = &message["usage"];
        spend.record(&noa_code_agent::RecordedUsage {
            model: message["model"].as_str().map(str::to_owned),
            tokens: noa_code_core::TokenUsage {
                input_tokens: usage["input_tokens"].as_u64(),
                output_tokens: usage["output_tokens"].as_u64(),
                cache_read_input_tokens: usage["cache_read_input_tokens"].as_u64(),
                cache_write_input_tokens: usage["cache_creation_input_tokens"].as_u64(),
                fast: usage["speed"] == "fast",
                inference_geo: usage["inference_geo"]
                    .as_str()
                    .and_then(noa_code_core::InferenceGeo::parse),
                ..Default::default()
            },
            ..Default::default()
        });
    }
    spend.result().0
}
