use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use noa_code_tools::ChildGroup;
use reqwest::Url;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{Instant, timeout_at};

use super::Config;

const MAX_HEADER: usize = 8192;
const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_DIAGNOSTICS: usize = 100;
const MAX_DIAGNOSTIC_FILES: usize = 128;
const MAX_URI_BYTES: usize = 16 * 1024;
const DIAGNOSTIC_QUIET: Duration = Duration::from_millis(175);

#[derive(Debug)]
pub(super) enum Error {
    Transport(io::Error),
    Response(String),
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Transport(error)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(error) => error.fmt(formatter),
            Self::Response(message) => formatter.write_str(message),
        }
    }
}

pub(super) struct Connection {
    _group: ChildGroup,
    child: Child,
    input: ChildStdin,
    output: Frames,
    next_id: u64,
    documents: BTreeMap<String, Document>,
    reports: BTreeMap<String, DiagnosticReport>,
    report_sequence: u64,
    incremental: bool,
    save_text: Option<bool>,
    workspace: Value,
    settings: Value,
}

struct Document {
    version: i32,
    digest: u64,
    end: Value,
}

#[derive(Clone)]
struct DiagnosticReport {
    version: Option<i32>,
    issues: Arc<[Diagnostic]>,
    sequence: u64,
}

#[derive(Clone)]
pub(super) struct Diagnostic {
    pub(super) line: u64,
    pub(super) column: u64,
    pub(super) severity: u64,
    pub(super) message: String,
    source: Option<String>,
    code: Option<String>,
}

impl Diagnostic {
    fn parse(value: &Value) -> Option<Self> {
        let severity = value["severity"].as_u64().unwrap_or(1);
        if !matches!(severity, 1 | 2) {
            return None;
        }
        let start = &value["range"]["start"];
        let position = |value: &Value| value.as_u64().filter(|v| u32::try_from(*v).is_ok());
        let label = |text: &str| text.chars().take(128).collect::<String>();
        Some(Self {
            line: position(&start["line"])? + 1,
            column: position(&start["character"])? + 1,
            severity,
            message: value["message"].as_str()?.chars().take(1000).collect(),
            source: value["source"].as_str().map(label),
            code: value["code"]
                .as_str()
                .map(label)
                .or_else(|| value["code"].as_i64().map(|code| code.to_string())),
        })
    }

    fn same_issue(&self, other: &Self) -> bool {
        self.severity == other.severity
            && self.message == other.message
            && self.source == other.source
            && self.code == other.code
    }
}

impl Connection {
    pub(super) async fn start(config: &Config, folder: &Path) -> Result<Self, Error> {
        let root = Url::from_file_path(folder)
            .map_err(|()| invalid("Cannot make a language server workspace URI"))?;
        let workspace = json!({
            "uri": root.as_str(),
            "name": folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy(),
        });
        let mut child = Command::new(&config.command)
            .current_dir(folder)
            .args(&config.args)
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("CLAUDE_CODE_SESSION_ACCESS_TOKEN")
            .env_remove("AWS_BEARER_TOKEN_BEDROCK")
            .env_remove("ANTHROPIC_AWS_API_KEY")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN")
            .env_remove("ANTHROPIC_IDENTITY_TOKEN_FILE")
            .env_remove("ANTHROPIC_FOUNDRY_API_KEY")
            .env_remove("ANTHROPIC_FOUNDRY_AUTH_TOKEN")
            .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
            .env_remove("OPENAI_API_KEY")
            .env_remove("TYPESAFE_API_KEY")
            .env_remove("BASH_ENV")
            .env_remove("ENV")
            .envs(&config.env)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        noa_code_tools::cgroup::attach_pid(
            child.id(),
            noa_code_tools::cgroup::ProcessKind::Lsp,
            false,
        );
        let mut connection = Self {
            _group: ChildGroup::for_child(&child),
            input: child.stdin.take().expect("piped language server input"),
            output: Frames::new(child.stdout.take().expect("piped language server output")),
            child,
            next_id: 0,
            documents: BTreeMap::new(),
            reports: BTreeMap::new(),
            report_sequence: 0,
            incremental: false,
            save_text: None,
            workspace,
            settings: config.settings.clone(),
        };
        let initialized = connection
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootPath": folder.to_string_lossy(),
                    "rootUri": root.as_str(),
                    "workspaceFolders": [&connection.workspace],
                    "initializationOptions": config.initialization_options,
                    "clientInfo": {"name": "noa-code"},
                    "capabilities": {
                        "general": {"positionEncodings": ["utf-16"]},
                        "workspace": {"configuration": true, "workspaceFolders": true},
                        "textDocument": {
                            "hover": {"contentFormat": ["markdown", "plaintext"]},
                            "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
                            "definition": {"linkSupport": true},
                            "implementation": {"linkSupport": true},
                            "publishDiagnostics": {"versionSupport": true}
                        }
                    }
                }),
            )
            .await?;
        if initialized["capabilities"]["positionEncoding"]
            .as_str()
            .is_some_and(|encoding| encoding != "utf-16")
        {
            return Err(Error::Response(
                "Language server does not support UTF-16 positions".into(),
            ));
        }
        let sync = &initialized["capabilities"]["textDocumentSync"];
        connection.incremental = sync.as_u64().or_else(|| sync["change"].as_u64()) == Some(2);
        connection.save_text = match &sync["save"] {
            Value::Bool(true) => Some(false),
            Value::Object(save) => {
                Some(save.get("includeText").and_then(Value::as_bool) == Some(true))
            }
            _ => None,
        };
        connection.notify("initialized", json!({})).await?;
        if !config.settings.is_null() {
            connection
                .notify(
                    "workspace/didChangeConfiguration",
                    json!({"settings":config.settings}),
                )
                .await?;
        }
        Ok(connection)
    }

    pub(super) async fn sync_document(
        &mut self,
        uri: &str,
        language: &str,
        text: &str,
    ) -> Result<(), Error> {
        let digest = document_digest(text);
        let end = document_end(text);
        if let Some(document) = self.documents.get_mut(uri) {
            if document.digest == digest {
                return Ok(());
            }
            document.version += 1;
            let version = document.version;
            let mut change = json!({"text": text});
            if self.incremental {
                change["range"] = json!({"start":{"line":0,"character":0},"end":document.end});
            }
            document.end = end;
            document.digest = digest;
            self.notify(
                "textDocument/didChange",
                json!({
                    "textDocument":{"uri":uri,"version":version},
                    "contentChanges":[change]
                }),
            )
            .await?;
        } else {
            self.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument":{"uri":uri,"version":1,"languageId":language,"text":text}
                }),
            )
            .await?;
            if let Some(report) = self.reports.get_mut(uri) {
                report.version = None;
            }
            self.documents.insert(
                uri.into(),
                Document {
                    version: 1,
                    digest,
                    end,
                },
            );
        }
        Ok(())
    }

    pub(super) async fn request(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        loop {
            let message = self.output.read().await?;
            if message["method"].is_string() {
                self.auxiliary(&message).await?;
            } else if message["id"] == id {
                if let Some(result) = message.get("result") {
                    return Ok(result.clone());
                }
                if let Some(code) = message["error"]["code"].as_i64() {
                    return Err(Error::Response(format!(
                        "{method} returned language server error {code}"
                    )));
                }
                return Err(invalid("Invalid language server response").into());
            }
        }
    }

    pub(super) fn has_diagnostics(&self, uri: &str, text: &str) -> bool {
        self.documents.get(uri).is_some_and(|doc| {
            self.reports
                .get(uri)
                .is_some_and(|report| report.version == Some(doc.version))
                && doc.digest == document_digest(text)
        })
    }

    pub(super) async fn drain_diagnostics(&mut self, wait: Duration) -> Result<(), Error> {
        let deadline = Instant::now() + wait;
        while Instant::now() < deadline {
            let Ok(message) = timeout_at(deadline, self.output.read()).await else {
                break;
            };
            self.auxiliary(&message?).await?;
        }
        Ok(())
    }

    pub(super) async fn diagnostics(
        &mut self,
        uri: &str,
        saved: Option<&str>,
        wait: Duration,
    ) -> Result<BTreeMap<String, Vec<Diagnostic>>, Error> {
        let mut baseline = saved.map(|_| self.reports.clone());
        let since = self.report_sequence;
        if let Some((source, include_text)) = saved.zip(self.save_text) {
            let mut params = json!({"textDocument":{"uri":uri}});
            if include_text {
                params["text"] = json!(source);
            }
            self.notify("textDocument/didSave", params).await?;
        }
        let deadline = Instant::now() + wait;
        let mut until = deadline;
        let mut edited_received = false;
        while Instant::now() < until {
            let Ok(message) = timeout_at(until, self.output.read()).await else {
                break;
            };
            let Some(reported) = self.auxiliary(&message?).await? else {
                continue;
            };
            let report = &self.reports[&reported];
            if !self.current_report(&reported, report) {
                if let Some(baseline) = &mut baseline {
                    baseline.insert(reported, report.clone());
                }
                continue;
            }
            edited_received |= reported == uri;
            if edited_received {
                until = deadline.min(Instant::now() + DIAGNOSTIC_QUIET);
            }
        }
        let Some(baseline) = baseline else {
            return Ok(BTreeMap::new());
        };
        Ok(self
            .reports
            .iter()
            .filter_map(|(path, report)| {
                if report.sequence <= since || !self.current_report(path, report) {
                    return None;
                }
                let mut previous = baseline
                    .get(path)
                    .map_or_else(Vec::new, |before| before.issues.iter().collect::<Vec<_>>());
                let issues = report
                    .issues
                    .iter()
                    .filter(|issue| {
                        if let Some(index) =
                            previous.iter().position(|prior| issue.same_issue(prior))
                        {
                            previous.swap_remove(index);
                            false
                        } else {
                            true
                        }
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                (!issues.is_empty()).then(|| (path.clone(), issues))
            })
            .collect())
    }

    fn current_report(&self, uri: &str, report: &DiagnosticReport) -> bool {
        self.documents
            .get(uri)
            .is_none_or(|doc| report.version == Some(doc.version))
    }

    async fn auxiliary(&mut self, message: &Value) -> io::Result<Option<String>> {
        let Some(method) = message["method"].as_str() else {
            return Ok(None);
        };
        let params = &message["params"];
        if let Some(id) = message.get("id") {
            self.server_request(id, method, params).await?;
        } else if method == "textDocument/publishDiagnostics" {
            return Ok(self.publish(params));
        }
        Ok(None)
    }

    fn publish(&mut self, params: &Value) -> Option<String> {
        let uri = params["uri"].as_str()?;
        if !uri.starts_with("file:") || uri.len() > MAX_URI_BYTES {
            return None;
        }
        let current_version = self.documents.get(uri).map(|document| document.version);
        let version = match params.get("version").filter(|version| !version.is_null()) {
            Some(version) => Some(i32::try_from(version.as_i64()?).ok()?),
            None => current_version,
        };
        let previous = self.reports.get(uri);
        if version
            .zip(current_version)
            .is_some_and(|(version, current)| version > current)
            || version
                .zip(previous.and_then(|prior| prior.version))
                .is_some_and(|(version, prior)| version < prior)
        {
            return None;
        }
        let issues = params["diagnostics"]
            .as_array()?
            .iter()
            .filter_map(Diagnostic::parse)
            .take(MAX_DIAGNOSTICS)
            .collect::<Arc<[_]>>();
        if previous.is_none()
            && self.reports.len() == MAX_DIAGNOSTIC_FILES
            && let Some(old) = self
                .reports
                .iter()
                .min_by_key(|(_, report)| report.sequence)
                .map(|(path, _)| path.clone())
        {
            self.reports.remove(&old);
        }
        self.report_sequence += 1;
        self.reports.insert(
            uri.into(),
            DiagnosticReport {
                version,
                issues,
                sequence: self.report_sequence,
            },
        );
        Some(uri.into())
    }

    async fn server_request(&mut self, id: &Value, method: &str, params: &Value) -> io::Result<()> {
        let result = match method {
            "workspace/workspaceFolders" => json!([self.workspace]),
            "workspace/configuration" => {
                let values = params["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|item| {
                        item["section"]
                            .as_str()
                            .filter(|section| !section.is_empty())
                            .map_or(&self.settings, |section| {
                                section
                                    .split('.')
                                    .fold(&self.settings, |value, part| &value[part])
                            })
                            .clone()
                    })
                    .collect::<Vec<_>>();
                json!(values)
            }
            "workspace/applyEdit" => json!({"applied":false,"failureReason":"LSP is read-only"}),
            "window/workDoneProgress/create"
            | "client/registerCapability"
            | "client/unregisterCapability" => Value::Null,
            _ => {
                return self
                    .send(json!({"jsonrpc":"2.0","id":id,
                "error":{"code":-32601,"message":"Method not supported"}}))
                    .await;
            }
        };
        self.send(json!({"jsonrpc":"2.0","id":id,"result":result}))
            .await
    }

    async fn notify(&mut self, method: &str, params: Value) -> io::Result<()> {
        self.send(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await
    }

    async fn send(&mut self, message: Value) -> io::Result<()> {
        let body = serde_json::to_vec(&message)?;
        self.input
            .write_all(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes())
            .await?;
        self.input.write_all(&body).await?;
        self.input.flush().await
    }

    pub(super) async fn shutdown(mut self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, async {
            self.request("shutdown", Value::Null).await?;
            self.notify("exit", Value::Null).await?;
            self.child.wait().await?;
            Ok::<_, Error>(())
        })
        .await;
    }
}

struct Frames {
    output: BufReader<ChildStdout>,
    header_bytes: usize,
    line: Vec<u8>,
    content_length: Option<usize>,
    body: Option<Vec<u8>>,
    received: usize,
}

impl Frames {
    fn new(output: ChildStdout) -> Self {
        Self {
            output: BufReader::new(output),
            header_bytes: 0,
            line: Vec::new(),
            content_length: None,
            body: None,
            received: 0,
        }
    }

    async fn read(&mut self) -> io::Result<Value> {
        while self.body.is_none() {
            let remaining = MAX_HEADER - self.header_bytes;
            let size = (&mut self.output)
                .take((remaining + 1).saturating_sub(self.line.len()) as u64)
                .read_until(b'\n', &mut self.line)
                .await?;
            if size == 0 {
                if self.line.len() > remaining {
                    return Err(invalid("Language server header exceeds 8 KiB"));
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Language server closed stdout",
                ));
            }
            if self.line.len() > remaining {
                return Err(invalid("Language server header exceeds 8 KiB"));
            }
            self.header_bytes += self.line.len();
            let header = std::str::from_utf8(&self.line)
                .ok()
                .and_then(|line| line.strip_suffix("\r\n"))
                .ok_or_else(|| invalid("Invalid language server header"))?;
            if header.is_empty() {
                let length = self
                    .content_length
                    .take()
                    .ok_or_else(|| invalid("Missing language server content length"))?;
                self.body = Some(vec![0; length]);
                break;
            }
            let (name, value) = header
                .split_once(':')
                .ok_or_else(|| invalid("Invalid language server header"))?;
            if name.eq_ignore_ascii_case("Content-Length") {
                if self.content_length.is_some() {
                    return Err(invalid("Duplicate language server content length"));
                }
                self.content_length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .ok()
                        .filter(|length| *length <= MAX_FRAME)
                        .ok_or_else(|| invalid("Invalid language server message length"))?,
                );
            }
            self.line.clear();
        }
        let body = self
            .body
            .as_mut()
            .expect("complete language server headers");
        while self.received < body.len() {
            let read = self.output.read(&mut body[self.received..]).await?;
            if read == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Language server closed stdout",
                ));
            }
            self.received += read;
        }
        self.header_bytes = 0;
        self.line.clear();
        self.received = 0;
        let body = self.body.take().expect("complete language server frame");
        serde_json::from_slice(&body).map_err(|_| invalid("Invalid JSON on language server stdout"))
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn document_digest(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn document_end(text: &str) -> Value {
    let mut line = 0;
    let mut character = 0;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, '\r' | '\n') {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            line += 1;
            character = 0;
        } else {
            character += ch.len_utf16();
        }
    }
    json!({"line":line,"character":character})
}
