use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use noa_code_anthropic::{HeaderFuture, HeaderSource};
use noa_code_core::ModelError;
use serde_json::Value;
use tokio::sync::Mutex;
use tokio::time::Instant;

pub(crate) const SETTING: &str = "customHeadersHelper";
pub(crate) const TTL_ENV: &str = "CLAUDE_CODE_CUSTOM_HEADERS_HELPER_TTL_MS";
pub(crate) const DEFAULT_TTL_MS: u64 = 300_000;
const TIMEOUT: Duration = Duration::from_secs(30);
const JWT_MARGIN_SECS: u64 = 30;

pub(crate) struct CustomHeadersHelper {
    command: String,
    cwd: PathBuf,
    ttl: Duration,
    cache: Mutex<Option<Cached>>,
    last_error: std::sync::Mutex<Option<String>>,
}

struct Cached {
    headers: Vec<(String, String)>,
    created: Instant,
    expiring_jwt: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rerun {
    First,
    Interval,
    ExpiringJwt,
    Rejected,
}

impl CustomHeadersHelper {
    pub(crate) fn new(command: String, cwd: &Path, ttl_ms: u64) -> Self {
        Self {
            command,
            cwd: cwd.to_owned(),
            ttl: Duration::from_millis(ttl_ms),
            cache: Mutex::new(None),
            last_error: std::sync::Mutex::new(None),
        }
    }

    pub(crate) fn command(&self) -> &str {
        &self.command
    }

    pub(crate) fn ttl_ms(&self) -> u64 {
        self.ttl.as_millis().try_into().unwrap_or(u64::MAX)
    }

    pub(crate) fn last_error(&self) -> Option<String> {
        self.last_error.lock().expect("helper error").clone()
    }

    async fn run(&self) -> Result<Vec<(String, String)>, ModelError> {
        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .args(["-c", &self.command])
            .current_dir(&self.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(
            TIMEOUT,
            crate::api_key_helper::read_output(command, helper_error),
        )
        .await
        .map_err(|_| helper_error("command took longer than 30 seconds"))??;
        parse_headers(&output)
    }
}

impl HeaderSource for CustomHeadersHelper {
    fn headers(&self, rejected: bool) -> HeaderFuture<'_> {
        Box::pin(async move {
            let mut cache = self.cache.lock().await;
            let rerun = match cache.as_ref() {
                None => Rerun::First,
                Some(_) if rejected => Rerun::Rejected,
                Some(cached)
                    if cached
                        .expiring_jwt
                        .is_some_and(|expiry| expiry <= unix_seconds() + JWT_MARGIN_SECS) =>
                {
                    Rerun::ExpiringJwt
                }
                Some(cached) if cached.created.elapsed() >= self.ttl => Rerun::Interval,
                Some(cached) => return cached.headers.clone(),
            };
            match self.run().await {
                Ok(headers) => {
                    *self.last_error.lock().expect("helper error") = None;
                    let now = unix_seconds();
                    let expiring_jwt = headers
                        .iter()
                        .filter_map(|(_, value)| {
                            let token = value
                                .split_once(' ')
                                .map_or(value.as_str(), |(_, token)| token.trim());
                            crate::api_key_helper::jwt_expiration(token)
                        })
                        .filter(|expiry| *expiry > now + JWT_MARGIN_SECS)
                        .min();
                    *cache = Some(Cached {
                        headers: headers.clone(),
                        created: Instant::now(),
                        expiring_jwt,
                    });
                    headers
                }
                Err(error) => {
                    let detail = match error {
                        ModelError::Protocol(detail) => detail,
                        error => error.to_string(),
                    };
                    *self.last_error.lock().expect("helper error") = Some(detail);
                    match (rerun, cache.as_mut()) {
                        (Rerun::Interval, Some(cached)) => {
                            cached.created = Instant::now();
                            cached.headers.clone()
                        }
                        _ => {
                            *cache = None;
                            Vec::new()
                        }
                    }
                }
            }
        })
    }
}

fn parse_headers(output: &str) -> Result<Vec<(String, String)>, ModelError> {
    let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(output.trim()) else {
        return Err(helper_error(
            "the command must print a JSON object of string values",
        ));
    };
    fields
        .into_iter()
        .map(|(name, value)| {
            let Value::String(value) = value else {
                return Err(helper_error(&format!(
                    "the value of {name} is not a string"
                )));
            };
            let lower = name.to_ascii_lowercase();
            if matches!(lower.as_str(), "authorization" | "host" | "x-api-key")
                || lower.starts_with("if-")
                || lower.starts_with("anthropic-")
            {
                return Err(helper_error(&format!("the command may not set {name}")));
            }
            if reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err()
                || reqwest::header::HeaderValue::from_str(&value).is_err()
            {
                return Err(helper_error(&format!("{name} is not a valid HTTP header")));
            }
            Ok((name, value))
        })
        .collect()
}

fn helper_error(detail: &str) -> ModelError {
    ModelError::Protocol(format!("customHeadersHelper: {detail}"))
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_must_be_an_object_of_allowed_string_headers() {
        assert_eq!(
            parse_headers(r#"{"X-Workspace-Token":"abc123"}"#).unwrap(),
            [("X-Workspace-Token".to_owned(), "abc123".to_owned())]
        );
        for rejected in [
            "X-Token: abc",
            r#"["abc"]"#,
            r#"{"X-Count":1}"#,
            r#"{"Authorization":"Bearer abc"}"#,
            r#"{"host":"example.test"}"#,
            r#"{"X-API-Key":"abc"}"#,
            r#"{"If-Match":"abc"}"#,
            r#"{"anthropic-beta":"abc"}"#,
            r#"{"bad header":"abc"}"#,
        ] {
            assert!(parse_headers(rejected).is_err(), "{rejected}");
        }
    }

    fn counting_helper(directory: &Path, script: &str, ttl_ms: u64) -> CustomHeadersHelper {
        let command =
            format!("n=$(cat count 2>/dev/null || echo 0); n=$((n+1)); echo $n > count; {script}");
        CustomHeadersHelper::new(command, directory, ttl_ms)
    }

    #[tokio::test]
    async fn headers_are_cached_until_the_interval_or_a_rejection() {
        let directory = noa_code_tools::tempdir().unwrap();
        let helper = counting_helper(directory.path(), r#"printf '{"X-Run":"%s"}' "$n""#, 60_000);
        let run = |value: &str| vec![("X-Run".to_owned(), value.to_owned())];
        assert_eq!(helper.headers(false).await, run("1"));
        assert_eq!(helper.headers(false).await, run("1"));
        assert_eq!(helper.headers(true).await, run("2"));
        let expired = counting_helper(directory.path(), r#"printf '{"X-Run":"%s"}' "$n""#, 0);
        assert_eq!(expired.headers(false).await, run("3"));
        assert_eq!(expired.headers(false).await, run("4"));
    }

    #[tokio::test]
    async fn a_failed_interval_rerun_keeps_the_headers_and_a_failed_first_run_sends_none() {
        let directory = noa_code_tools::tempdir().unwrap();
        let helper = counting_helper(
            directory.path(),
            r#"[ "$n" = 1 ] || exit 3; printf '{"X-Run":"%s"}' "$n""#,
            0,
        );
        let first = vec![("X-Run".to_owned(), "1".to_owned())];
        assert_eq!(helper.headers(false).await, first);
        assert_eq!(helper.headers(false).await, first);
        assert!(helper.last_error().unwrap().contains("exited"));
        assert!(helper.headers(true).await.is_empty());
        let failing = CustomHeadersHelper::new(
            r#"printf '{"Authorization":"Bearer x"}'"#.into(),
            directory.path(),
            60_000,
        );
        assert!(failing.headers(false).await.is_empty());
        assert!(failing.last_error().unwrap().contains("Authorization"));
        assert_eq!(
            crate::custom_headers_row(Some(&failing)),
            "\nCustom headers  customHeadersHelper: the command may not set Authorization"
        );
        assert_eq!(
            crate::custom_headers_row(Some(&helper)),
            format!("\nCustom headers  {}", helper.last_error().unwrap())
        );
        assert_eq!(crate::custom_headers_row(None), "");
    }

    #[tokio::test]
    async fn a_jwt_about_to_expire_reruns_the_command() {
        let directory = noa_code_tools::tempdir().unwrap();
        let soon = unix_seconds() + JWT_MARGIN_SECS + 2;
        let payload: String = format!(r#"{{"exp":{soon}}}"#)
            .bytes()
            .map(|byte| format!("{byte:08b}"))
            .collect();
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let encoded: String = payload
            .as_bytes()
            .chunks(6)
            .map(|bits| {
                let bits = std::str::from_utf8(bits).unwrap();
                let value = u8::from_str_radix(&format!("{bits:0<6}"), 2).unwrap();
                char::from(alphabet[usize::from(value)])
            })
            .collect();
        let helper = counting_helper(
            directory.path(),
            &format!(r#"printf '{{"X-Token":"Bearer h.{encoded}.s%s"}}' "$n""#),
            60_000,
        );
        let first = helper.headers(false).await;
        assert!(first[0].1.ends_with(".s1"), "{first:?}");
        tokio::time::sleep(Duration::from_millis(2_100)).await;
        let second = helper.headers(false).await;
        assert!(second[0].1.ends_with(".s2"), "{second:?}");
    }
}
