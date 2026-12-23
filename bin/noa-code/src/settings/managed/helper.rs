use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

const OUTPUT_LIMIT: u64 = 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 10_000;
const MIN_TIMEOUT_MS: u64 = 1_000;
const MIN_REFRESH_MS: u64 = 60_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HelperConfig {
    path: PathBuf,
    timeout: Duration,
    refresh: Option<Duration>,
}

impl HelperConfig {
    pub(super) fn parse(value: &Value) -> io::Result<Self> {
        let invalid = |message: &str| io::Error::other(format!("policyHelper: {message}"));
        let value = value
            .as_object()
            .ok_or_else(|| invalid("must be an object"))?;
        let raw = value
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("path is required"))?;
        if !raw.starts_with('/')
            || raw.len() > 1 && raw.ends_with('/')
            || raw.contains("//")
            || raw.split('/').any(|part| part == "." || part == "..")
        {
            return Err(invalid(
                "path must be an absolute path in normalized form, without . or .. segments",
            ));
        }
        let milliseconds = |key: &str| match value.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_u64()
                .map(Some)
                .ok_or_else(|| invalid(&format!("{key} must be a non-negative integer"))),
        };
        let timeout = milliseconds("timeoutMs")?.unwrap_or(DEFAULT_TIMEOUT_MS);
        if timeout < MIN_TIMEOUT_MS {
            return Err(invalid("timeoutMs must be at least 1000"));
        }
        let refresh = match milliseconds("refreshIntervalMs")? {
            None | Some(0) => None,
            Some(interval) if interval >= MIN_REFRESH_MS => Some(Duration::from_millis(interval)),
            Some(_) => return Err(invalid("refreshIntervalMs must be 0 or at least 60000")),
        };
        Ok(Self {
            path: PathBuf::from(raw),
            timeout: Duration::from_millis(timeout),
            refresh,
        })
    }
}

struct Cached {
    config: HelperConfig,
    settings: Option<Map<String, Value>>,
    ran_at: Instant,
    failure: Option<String>,
}

static RUNS: Mutex<BTreeMap<PathBuf, Cached>> = Mutex::new(BTreeMap::new());

pub(super) fn managed_settings(config: &HelperConfig) -> io::Result<Option<Map<String, Value>>> {
    if let Some(cached) = RUNS
        .lock()
        .expect("policy helper runs")
        .get(&config.path)
        .filter(|cached| cached.config == *config)
    {
        return Ok(cached.settings.clone());
    }
    let settings = run(config).map_err(io::Error::other)?;
    RUNS.lock().expect("policy helper runs").insert(
        config.path.clone(),
        Cached {
            config: config.clone(),
            settings: settings.clone(),
            ran_at: Instant::now(),
            failure: None,
        },
    );
    Ok(settings)
}

pub(crate) fn refresh_due() -> bool {
    RUNS.lock()
        .expect("policy helper runs")
        .values()
        .any(|cached| {
            cached
                .config
                .refresh
                .is_some_and(|interval| cached.ran_at.elapsed() >= interval)
        })
}

pub(crate) fn refresh() -> bool {
    let due: Vec<HelperConfig> = RUNS
        .lock()
        .expect("policy helper runs")
        .values()
        .filter(|cached| {
            cached
                .config
                .refresh
                .is_some_and(|interval| cached.ran_at.elapsed() >= interval)
        })
        .map(|cached| cached.config.clone())
        .collect();
    let mut changed = false;
    for config in due {
        let result = run(&config);
        let mut runs = RUNS.lock().expect("policy helper runs");
        let Some(cached) = runs.get_mut(&config.path) else {
            continue;
        };
        cached.ran_at = Instant::now();
        match result {
            Ok(settings) => {
                changed |= cached.settings != settings;
                cached.settings = settings;
                cached.failure = None;
            }
            Err(reason) => {
                eprintln!(
                    "noa-code: Policy helper refresh failed; keeping the last policy: {reason}"
                );
                cached.failure = Some(reason);
            }
        }
    }
    changed
}

fn reader(
    mut stream: impl Read + Send + 'static,
    overflow: Arc<AtomicBool>,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = (&mut stream)
            .take(OUTPUT_LIMIT + 1)
            .read_to_end(&mut output);
        if output.len() as u64 > OUTPUT_LIMIT {
            overflow.store(true, Ordering::Relaxed);
        }
        output
    })
}

fn run(config: &HelperConfig) -> Result<Option<Map<String, Value>>, String> {
    let path = &config.path;
    let label = path.display();
    let failed = |reason: String| format!("Policy helper {label} failed: {reason}");
    let deadline = Instant::now() + config.timeout;
    if !std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err(failed("no regular file is at its path".into()));
    }
    let mut command = Command::new(path);
    command
        .env("CLAUDE_CODE_VERSION", env!("CARGO_PKG_VERSION"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = loop {
        match command.spawn() {
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            result => {
                break result.map_err(|error| failed(format!("it did not start: {error}")))?;
            }
        }
    };
    let overflow = Arc::new(AtomicBool::new(false));
    let stdout = reader(child.stdout.take().expect("piped stdout"), overflow.clone());
    let stderr = reader(child.stderr.take().expect("piped stderr"), overflow.clone());
    let status = loop {
        if overflow.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(failed(
                "it wrote more than 1 MiB to stdout or stderr".into(),
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed(format!(
                    "it was still running after timeoutMs ({} ms)",
                    config.timeout.as_millis()
                )));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(error) => return Err(failed(error.to_string())),
        }
    };
    let stdout = stdout.join().unwrap_or_default();
    let stderr = stderr.join().unwrap_or_default();
    if overflow.load(Ordering::Relaxed) {
        return Err(failed(
            "it wrote more than 1 MiB to stdout or stderr".into(),
        ));
    }
    if !status.success() {
        let output = if stderr.iter().all(u8::is_ascii_whitespace) {
            &stdout
        } else {
            &stderr
        };
        return Err(failed(format!(
            "it exited with {status}: {}",
            String::from_utf8_lossy(output).trim()
        )));
    }
    envelope(&stdout).map_err(failed)
}

fn envelope(stdout: &[u8]) -> Result<Option<Map<String, Value>>, String> {
    let envelope = serde_json::from_slice::<Value>(stdout)
        .ok()
        .and_then(|value| match value {
            Value::Object(envelope) => Some(envelope),
            _ => None,
        })
        .ok_or("its stdout is not a single JSON object")?;
    match envelope.get("managedSettings") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(settings)) => Ok(Some(settings.clone())),
        Some(_) => Err("managedSettings must be a JSON object".into()),
    }
}

pub(super) fn configured(layers: &[Map<String, Value>]) -> Option<&Value> {
    layers
        .iter()
        .rev()
        .find_map(|layer| layer.get("policyHelper"))
}

#[cfg(test)]
pub(super) fn forget(path: &std::path::Path) {
    RUNS.lock().expect("policy helper runs").remove(path);
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;

    fn helper(directory: &Path, name: &str, script: &str) -> PathBuf {
        let path = directory.join(name);
        noa_code_tools::subprocess::write_executable(&path, format!("#!/bin/sh\n{script}\n"))
            .unwrap();
        path
    }

    fn config(path: &Path, extra: Value) -> HelperConfig {
        let mut value = json!({"path": path});
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        HelperConfig::parse(&value).unwrap()
    }

    #[test]
    fn helper_configuration_follows_the_documented_limits() {
        let parse = |value: Value| HelperConfig::parse(&value);
        let parsed = parse(json!({"path":"/usr/local/bin/claude-policy"})).unwrap();
        assert_eq!(parsed.timeout, Duration::from_millis(10_000));
        assert_eq!(parsed.refresh, None);
        let parsed =
            parse(json!({"path":"/opt/policy","timeoutMs":5000,"refreshIntervalMs":300000}))
                .unwrap();
        assert_eq!(parsed.timeout, Duration::from_millis(5000));
        assert_eq!(parsed.refresh, Some(Duration::from_millis(300_000)));
        assert_eq!(
            parse(json!({"path":"/opt/policy","refreshIntervalMs":0}))
                .unwrap()
                .refresh,
            None
        );
        for invalid in [
            json!({}),
            json!({"path":"relative/policy"}),
            json!({"path":"/opt/./policy"}),
            json!({"path":"/opt/../policy"}),
            json!({"path":"/opt//policy"}),
            json!({"path":"/opt/policy","timeoutMs":999}),
            json!({"path":"/opt/policy","refreshIntervalMs":59_999}),
            json!({"path":"/opt/policy","timeoutMs":"5000"}),
            json!("/opt/policy"),
        ] {
            assert!(parse(invalid.clone()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn helper_runs_without_arguments_and_reads_the_managed_settings_envelope() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let path = helper(
            fixture.path(),
            "policy",
            r#"printf '{"managedSettings":{"argc":"%s","version":"%s"}}' "$#" "$CLAUDE_CODE_VERSION""#,
        );
        let settings = managed_settings(&config(&path, json!({})))
            .unwrap()
            .unwrap();
        assert_eq!(settings["argc"], "0");
        assert_eq!(settings["version"], env!("CARGO_PKG_VERSION"));
        let bare = helper(fixture.path(), "bare", r#"printf '{"model":"opus"}'"#);
        assert_eq!(managed_settings(&config(&bare, json!({}))).unwrap(), None);
    }

    #[test]
    fn helper_failures_refuse_with_the_documented_reasons() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let reason = |script: &str, name: &str, extra: Value| {
            let path = helper(fixture.path(), name, script);
            run(&config(&path, extra)).unwrap_err()
        };
        let failed = reason("echo denied >&2; echo ignored; exit 3", "stderr", json!({}));
        assert!(
            failed.contains("denied") && !failed.contains("ignored"),
            "{failed}"
        );
        let failed = reason("echo stdout-only; exit 4", "stdout", json!({}));
        assert!(failed.contains("stdout-only"), "{failed}");
        let failed = reason("echo partial; sleep 5", "slow", json!({"timeoutMs":1000}));
        assert!(
            failed.contains("timeoutMs (1000 ms)") && !failed.contains("partial"),
            "{failed}"
        );
        let failed = reason("echo '[]'", "array", json!({}));
        assert!(failed.contains("not a single JSON object"), "{failed}");
        let failed = reason(r#"echo '{"managedSettings":[]}'"#, "schema", json!({}));
        assert!(failed.contains("managedSettings must be"), "{failed}");
        let failed = reason("head -c 1048577 /dev/zero", "large", json!({}));
        assert!(failed.contains("1 MiB"), "{failed}");
        let missing = fixture.path().join("missing");
        assert!(
            run(&config(&missing, json!({})))
                .unwrap_err()
                .contains("no regular file")
        );
        let not_executable = fixture.path().join("plain");
        std::fs::write(&not_executable, "{}").unwrap();
        assert!(
            run(&config(&not_executable, json!({})))
                .unwrap_err()
                .contains("did not start")
        );
    }

    #[test]
    fn refresh_keeps_the_last_policy_after_a_failure_and_reports_changes() {
        let fixture = noa_code_tools::tempdir().unwrap();
        let output = fixture.path().join("output");
        std::fs::write(&output, r#"{"managedSettings":{"model":"first"}}"#).unwrap();
        let path = helper(
            fixture.path(),
            "refresh",
            &format!("cat {}", output.display()),
        );
        let config = config(&path, json!({"refreshIntervalMs":60000}));
        assert_eq!(
            managed_settings(&config).unwrap().unwrap()["model"],
            "first"
        );
        let expire = || {
            RUNS.lock().unwrap().get_mut(&path).unwrap().ran_at -= Duration::from_secs(61);
        };
        std::fs::write(&output, r#"{"managedSettings":{"model":"second"}}"#).unwrap();
        assert!(!refresh());
        expire();
        assert!(refresh_due());
        assert!(refresh());
        assert_eq!(
            managed_settings(&config).unwrap().unwrap()["model"],
            "second"
        );
        std::fs::write(&output, "not json").unwrap();
        expire();
        assert!(!refresh());
        assert_eq!(
            managed_settings(&config).unwrap().unwrap()["model"],
            "second"
        );
        forget(&path);
    }
}
