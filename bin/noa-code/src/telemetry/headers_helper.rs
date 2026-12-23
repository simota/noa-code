use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use noa_code_tools::ChildGroup;
use reqwest::header::{HeaderName, HeaderValue};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::sync::Mutex;

pub(crate) const DEFAULT_DEBOUNCE_MS: u64 = 1_740_000;
const HELPER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: u64 = 65_536;

struct CachedHeaders {
    headers: Vec<(String, String)>,
    fetched_at: Instant,
}

pub(crate) struct OtelHeadersHelper {
    command: String,
    cwd: PathBuf,
    debounce: Duration,
    cache: Mutex<Option<CachedHeaders>>,
    warned_once: AtomicBool,
}

impl OtelHeadersHelper {
    pub(crate) fn new(command: String, cwd: &Path, debounce_ms: u64) -> Self {
        Self {
            command,
            cwd: cwd.to_owned(),
            debounce: Duration::from_millis(debounce_ms),
            cache: Mutex::new(None),
            warned_once: AtomicBool::new(false),
        }
    }

    pub(crate) fn take_first_failure_warning(&self) -> bool {
        !self.warned_once.swap(true, Ordering::Relaxed)
    }

    pub(crate) async fn headers(&self) -> Result<Vec<(String, String)>, String> {
        let mut cache = self.cache.lock().await;
        if let Some(entry) = cache.as_ref()
            && self.debounce > Duration::ZERO
            && entry.fetched_at.elapsed() < self.debounce
        {
            return Ok(entry.headers.clone());
        }
        match self.execute().await {
            Ok(headers) => {
                *cache = Some(CachedHeaders {
                    headers: headers.clone(),
                    fetched_at: Instant::now(),
                });
                Ok(headers)
            }
            Err(error) => {
                *cache = None;
                Err(error)
            }
        }
    }

    async fn execute(&self) -> Result<Vec<(String, String)>, String> {
        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .args(["-c", &self.command])
            .current_dir(&self.cwd)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (key, _) in std::env::vars_os() {
            if key.to_str().is_some_and(|name| name.starts_with("OTEL_")) {
                command.env_remove(key);
            }
        }
        for secret in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_SESSION_ACCESS_TOKEN",
            "AWS_BEARER_TOKEN_BEDROCK",
            "ANTHROPIC_AWS_API_KEY",
            "ANTHROPIC_IDENTITY_TOKEN",
            "ANTHROPIC_IDENTITY_TOKEN_FILE",
            "OPENAI_API_KEY",
            "TYPESAFE_API_KEY",
        ] {
            command.env_remove(secret);
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("otelHeadersHelper: cannot start command: {error}"))?;
        let group = ChildGroup::for_child(&child);
        let mut stdout = child
            .stdout
            .take()
            .expect("piped otelHeadersHelper stdout")
            .take(MAX_OUTPUT + 1);
        let mut stderr = child
            .stderr
            .take()
            .expect("piped otelHeadersHelper stderr")
            .take(4096);
        let outcome = tokio::time::timeout(HELPER_TIMEOUT, async {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let (out_res, err_res, status_res) = tokio::join!(
                stdout.read_to_end(&mut out),
                stderr.read_to_end(&mut err),
                child.wait(),
            );
            (out_res, err_res, status_res, out, err)
        })
        .await;
        drop(group);
        let (out_res, _err_res, status_res, out, err) = match outcome {
            Ok(tuple) => tuple,
            Err(_) => return Err("otelHeadersHelper: command timed out".into()),
        };
        let status =
            status_res.map_err(|error| format!("otelHeadersHelper: wait failed: {error}"))?;
        if !status.success() {
            let detail = String::from_utf8_lossy(&err).trim().to_owned();
            return Err(if detail.is_empty() {
                format!("otelHeadersHelper: command exited with {status}")
            } else {
                format!("otelHeadersHelper: command exited with {status}: {detail}")
            });
        }
        out_res.map_err(|error| format!("otelHeadersHelper: cannot read stdout: {error}"))?;
        if out.len() as u64 > MAX_OUTPUT {
            return Err("otelHeadersHelper: output exceeds maximum size".into());
        }
        let text = String::from_utf8(out)
            .map_err(|_| "otelHeadersHelper: output is not valid UTF-8".to_owned())?;
        parse_headers_json(text.trim())
    }
}

pub(crate) fn parse_headers_json(raw: &str) -> Result<Vec<(String, String)>, String> {
    let parsed: Value = serde_json::from_str(raw)
        .map_err(|error| format!("otelHeadersHelper: invalid JSON output: {error}"))?;
    let Some(map) = parsed.as_object() else {
        return Err("otelHeadersHelper: output must be a JSON object".into());
    };
    let ordered: BTreeMap<&str, &Value> = map.iter().map(|(k, v)| (k.as_str(), v)).collect();
    let mut headers = Vec::with_capacity(ordered.len());
    for (name, value) in ordered {
        let Some(text) = value.as_str() else {
            return Err(format!(
                "otelHeadersHelper: header {name:?} value must be a string"
            ));
        };
        HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("otelHeadersHelper: invalid header name {name:?}"))?;
        HeaderValue::from_str(text)
            .map_err(|_| format!("otelHeadersHelper: invalid header value for {name:?}"))?;
        headers.push((name.to_owned(), text.to_owned()));
    }
    Ok(headers)
}
