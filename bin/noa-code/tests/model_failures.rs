use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

enum Reply {
    Respond(String),
    Hangup,
}

struct FakeAnthropic {
    base: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl FakeAnthropic {
    fn start(replies: Vec<Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut socket, _) = listener.accept().unwrap();
                let body = read_body(&mut socket);
                seen.lock().unwrap().push(body);
                if let Reply::Respond(response) = reply {
                    let _ = socket.write_all(response.as_bytes());
                }
            }
        });
        Self { base, requests }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

fn read_body(socket: &mut TcpStream) -> Value {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = socket.read(&mut chunk).unwrap();
        assert!(n > 0, "client closed before sending a full request");
        buf.extend_from_slice(&chunk[..n]);
        let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
        let length: usize = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |value| value.trim().parse().unwrap());
        if buf.len() >= head_end + 4 + length {
            return serde_json::from_slice(&buf[head_end + 4..head_end + 4 + length]).unwrap();
        }
    }
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

fn stream(body: &str) -> Reply {
    Reply::Respond(format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}"
    ))
}

fn status(line: &str, headers: &str) -> Reply {
    Reply::Respond(format!(
        "HTTP/1.1 {line}\r\ncontent-type: application/json\r\n{headers}content-length: 2\r\nconnection: close\r\n\r\n{{}}"
    ))
}

fn text_events(text: &str) -> Vec<Value> {
    vec![
        json!({"type":"message_start","message":{"usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
    ]
}

fn finished(mut events: Vec<Value>, stop: &str) -> String {
    events.push(json!({"type":"message_delta","delta":{"stop_reason":stop}}));
    events.push(json!({"type":"message_stop"}));
    sse(&events)
}

fn answer(text: &str) -> Reply {
    stream(&finished(text_events(text), "end_turn"))
}

fn empty_tool_use() -> Reply {
    stream(&finished(text_events("Malformed reply."), "tool_use"))
}

fn bash_call(id: &str, command: &str) -> Reply {
    let mut events = text_events("Running it.");
    events.push(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":id,"name":"bash","input":{}}}));
    events.push(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":json!({"command":command}).to_string()}}));
    events.push(json!({"type":"content_block_stop","index":1}));
    stream(&finished(events, "tool_use"))
}

fn overloaded_mid_stream() -> Reply {
    let mut events = text_events("partial answer that must not be kept");
    events.push(json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}));
    stream(&sse(&events))
}

fn cut_before_message_stop() -> Reply {
    stream(&sse(&text_events("this stream is cut")))
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "noa-code-model-failures-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        Self(dir)
    }

    fn repo(&self) -> PathBuf {
        self.0.join("repo")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn ran(&self) -> String {
        std::fs::read_to_string(self.repo().join("ran.log")).unwrap_or_default()
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn noa_code(server: &FakeAnthropic, workspace: &Workspace, args: &[&str], stdin: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noa-code"));
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if name.starts_with("NOA")
            || name.starts_with("ANTHROPIC")
            || name.starts_with("OPENAI")
            || name.starts_with("CLAUDE")
        {
            command.env_remove(name);
        }
    }
    let home = workspace.path("home");
    std::fs::create_dir_all(&home).unwrap();
    command
        .env("HOME", &home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"));
    let mut child = command
        .args(args)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", &server.base)
        .env("NOA_RESULT", workspace.path("report.txt"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn exec_args<'a>(repo: &'a Path, extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "exec",
        "--cwd",
        repo.to_str().unwrap(),
        "--permissions",
        "full",
    ];
    args.extend_from_slice(extra);
    args
}

fn tool_results(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .filter(|block| block["type"] == "tool_result")
        .map(|block| block["tool_use_id"].as_str().unwrap().to_owned())
        .collect()
}

fn user_texts(request: &Value) -> Vec<String> {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().unwrap())
        .filter_map(|block| block["text"].as_str().map(str::to_owned))
        .collect()
}

fn report(workspace: &Workspace) -> String {
    std::fs::read_to_string(workspace.path("report.txt")).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn exec_completes_a_tool_task_through_every_kind_of_transient_failure() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::start(vec![
        Reply::Hangup,
        status("529 Overloaded", "retry-after: 0\r\n"),
        bash_call("first", "echo first >> ran.log"),
        overloaded_mid_stream(),
        bash_call("second", "echo second >> ran.log"),
        cut_before_message_stop(),
        answer("All done."),
    ]);
    let repo = workspace.repo();
    let session = workspace.path("session.jsonl");
    let started = Instant::now();
    let output = noa_code(
        &server,
        &workspace,
        &exec_args(
            &repo,
            &[
                "--settings",
                r#"{"env":{"CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK":"1"}}"#,
                "--session",
                session.to_str().unwrap(),
                "run both commands",
            ],
        ),
        "",
    );
    let stderr = stderr(&output);

    assert!(output.status.success(), "{stderr}");
    assert_eq!(workspace.ran(), "first\nsecond\n");
    assert_eq!(report(&workspace), "All done.");
    assert_eq!(stderr.matches("Retrying in").count(), 4, "{stderr}");
    assert!(started.elapsed() < Duration::from_secs(30));

    let requests = server.requests();
    assert_eq!(requests.len(), 7);
    assert_eq!(requests[0]["messages"], requests[1]["messages"]);
    assert_eq!(requests[1]["messages"], requests[2]["messages"]);
    assert_eq!(requests[3]["messages"], requests[4]["messages"]);
    assert_eq!(requests[5]["messages"], requests[6]["messages"]);
    for pair in requests.windows(2) {
        let before = pair[0]["messages"].as_array().unwrap();
        let after = pair[1]["messages"].as_array().unwrap();
        assert_eq!(
            after[..before.len()],
            before[..],
            "history must be append-only"
        );
    }
    assert_eq!(tool_results(&requests[6]), ["first", "second"]);
    let sent = serde_json::to_string(&requests[6]).unwrap();
    assert!(!sent.contains("must not be kept"));
    assert!(!sent.contains("this stream is cut"));

    let saved = std::fs::read_to_string(&session).unwrap();
    assert!(!saved.contains("must not be kept"));
    assert!(!saved.contains("this stream is cut"));
}

#[test]
fn exec_does_not_retry_permanent_errors() {
    for line in ["400 Bad Request", "401 Unauthorized"] {
        let workspace = Workspace::new();
        let server = FakeAnthropic::start(vec![status(line, ""), answer("unreachable")]);
        let repo = workspace.repo();
        let output = noa_code(&server, &workspace, &exec_args(&repo, &["task"]), "");
        let stderr = stderr(&output);
        assert!(!output.status.success());
        assert_eq!(server.requests().len(), 1, "{line}");
        assert!(!stderr.contains("Retrying"), "{stderr}");
        assert!(
            report(&workspace).starts_with(&format!("Model request failed: HTTP {}", &line[..3])),
            "{}",
            report(&workspace)
        );
    }
}

#[test]
fn a_session_that_ran_out_of_retries_resumes_without_repeating_tool_calls() {
    let workspace = Workspace::new();
    let repo = workspace.repo();
    let session = workspace.path("session.jsonl");
    let overloaded = || status("529 Overloaded", "retry-after: 0\r\n");
    let mut replies = vec![bash_call("only", "echo once >> ran.log")];
    replies.extend((0..11).map(|_| overloaded()));
    let server = FakeAnthropic::start(replies);
    let output = noa_code(
        &server,
        &workspace,
        &exec_args(&repo, &["--session", session.to_str().unwrap(), "task"]),
        "",
    );
    assert!(!output.status.success());
    assert_eq!(server.requests().len(), 12);
    assert!(
        report(&workspace).contains("(after 11 attempts)"),
        "{}",
        report(&workspace)
    );
    assert_eq!(workspace.ran(), "once\n");

    let server = FakeAnthropic::start(vec![answer("Recovered.")]);
    let output = noa_code(
        &server,
        &workspace,
        &["exec", "--resume", session.to_str().unwrap()],
        "",
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&workspace), "Recovered.");
    assert_eq!(workspace.ran(), "once\n");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(tool_results(&requests[0]), ["only"]);
}

#[test]
fn the_repl_survives_a_failed_turn_and_keeps_its_conversation() {
    let workspace = Workspace::new();
    let repo = workspace.repo();
    let overloaded = || status("503 Service Unavailable", "retry-after: 0\r\n");
    let mut replies: Vec<_> = (0..11).map(|_| overloaded()).collect();
    replies.push(answer("Second turn answered."));
    let server = FakeAnthropic::start(replies);
    let output = noa_code(
        &server,
        &workspace,
        &[
            "repl",
            "--plain",
            "--cwd",
            repo.to_str().unwrap(),
            "--permissions",
            "full",
        ],
        "first question\nsecond question\n",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout.contains("Second turn answered."), "{stdout}");
    assert!(stderr(&output).contains("Model request failed: HTTP 503"));
    let requests = server.requests();
    assert_eq!(requests.len(), 12);
    let texts = user_texts(&requests[11]);
    assert_eq!(texts.len(), 2);
    assert!(texts[0].ends_with("first question"));
    assert_eq!(texts[1], "second question");
}

#[test]
fn exec_diagnostics_never_pass_model_controlled_escape_sequences_to_the_terminal() {
    let workspace = Workspace::new();
    let command = "printf '%s' ok; exit 3 # \u{1b}]52;c;cGF5bG9hZA==\u{7}\u{1b}[2J";
    let server = FakeAnthropic::start(vec![bash_call("c1", command), answer("Done.")]);
    let repo = workspace.repo();
    let output = noa_code(&server, &workspace, &exec_args(&repo, &["task"]), "");
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("▸ bash printf"), "{stderr}");
    assert!(stderr.contains("✗ bash: exit: 3"), "{stderr}");
    assert!(
        !stderr.contains('\u{1b}') && !stderr.contains('\u{7}'),
        "{stderr:?}"
    );
}

#[test]
fn empty_tool_use_after_a_retry_fails_without_poisoning_the_saved_session() {
    let workspace = Workspace::new();
    let repo = workspace.repo();
    let session = workspace.path("session.jsonl");
    let path = session.to_str().unwrap();
    let server = FakeAnthropic::start(vec![
        status("503 Service Unavailable", "retry-after: 0\r\n"),
        empty_tool_use(),
        answer("Recovered."),
    ]);
    let output = noa_code(
        &server,
        &workspace,
        &exec_args(&repo, &["--session", path, "first task"]),
        "",
    );
    assert!(!output.status.success());
    assert_eq!(server.requests().len(), 2);
    assert!(
        stderr(&output).contains("tool_use without a tool_use block (after 2 attempts)"),
        "{}",
        stderr(&output)
    );
    assert!(report(&workspace).starts_with("Model request failed: protocol:"));
    let saved = std::fs::read_to_string(&session).unwrap();
    assert!(!saved.contains("Malformed reply."));
    let output = noa_code(&server, &workspace, &["exec", "--resume", path], "");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&workspace), "Recovered.");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0]["messages"], requests[2]["messages"]);
}

#[test]
fn the_repl_accepts_the_next_task_after_an_empty_tool_use() {
    let workspace = Workspace::new();
    let repo = workspace.repo();
    let server = FakeAnthropic::start(vec![empty_tool_use(), answer("Second answer.")]);
    let output = noa_code(
        &server,
        &workspace,
        &[
            "repl",
            "--plain",
            "--cwd",
            repo.to_str().unwrap(),
            "--permissions",
            "read-only",
        ],
        "first task\nsecond task\n",
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&workspace), "Second answer.");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let texts = user_texts(&requests[1]);
    assert_eq!(texts.len(), 2);
    assert!(texts[0].ends_with("first task"));
    assert_eq!(texts[1], "second task");
    assert!(
        !requests[1]["messages"]
            .to_string()
            .contains("Malformed reply.")
    );
}

#[test]
fn a_saved_empty_tool_use_can_handoff_without_changing_the_source() {
    use std::os::unix::fs::OpenOptionsExt;

    let workspace = Workspace::new();
    let server = FakeAnthropic::start(vec![answer("Continued.")]);
    let source = workspace.path("old.jsonl");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&source)
        .unwrap();
    for record in [
        json!({"version":1,"cwd":workspace.repo().canonicalize().unwrap(),"provider":"anthropic",
            "model":"test","effort":"high","permissions":"read-only","compaction":true,"system":"test"}),
        json!({"message":{"role":"user","blocks":[{"type":"text","text":"original task"}]},"stop":null}),
        json!({"message":{"role":"assistant","blocks":[]},"stop":"tool_use"}),
    ] {
        writeln!(file, "{record}").unwrap();
    }
    drop(file);
    let original = std::fs::read(&source).unwrap();
    let path = source.to_str().unwrap();
    let output = noa_code(&server, &workspace, &["exec", "--resume", path], "");
    assert!(!output.status.success());
    assert!(stderr(&output).contains("--handoff"), "{}", stderr(&output));
    assert!(server.requests().is_empty());
    let output = noa_code(
        &server,
        &workspace,
        &["exec", "--resume", path, "--handoff", "next task"],
        "",
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&workspace), "Continued.");
    assert_eq!(std::fs::read(source).unwrap(), original);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let tasks = user_texts(&requests[0]);
    assert_eq!(tasks.len(), 1);
    assert!(tasks[0].contains("original task"));
    assert!(tasks[0].ends_with("next task"));
}

#[test]
fn a_plain_proxy_host_stops_the_start_when_scheme_repair_is_disabled() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::start(vec![answer("unused")]);
    let repo = workspace.repo();
    let settings = r#"{"env":{"HTTPS_PROXY":"proxy.invalid:8080","CLAUDE_CODE_DISABLE_PROXY_SCHEME_REPAIR":"1"}}"#;
    let output = noa_code(
        &server,
        &workspace,
        &exec_args(&repo, &["--settings", settings, "say hi"]),
        "",
    );
    let stderr = stderr(&output);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("HTTPS_PROXY is set to a plain host:port"),
        "{stderr}"
    );
}
