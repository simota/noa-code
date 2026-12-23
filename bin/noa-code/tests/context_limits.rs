use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const CONTEXT_BYTES: usize = 400_000;

struct Request {
    bytes: usize,
    body: Value,
}

struct LimitedAnthropic {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl LimitedAnthropic {
    fn start(replies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            let mut replies = replies.into_iter();
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let body = read_body(&mut socket);
                let bytes = body.len();
                seen.lock().unwrap().push(Request {
                    bytes,
                    body: serde_json::from_slice(&body).unwrap(),
                });
                let response = if bytes > CONTEXT_BYTES {
                    too_long(bytes)
                } else {
                    replies
                        .next()
                        .expect("an unexpected request reached the model")
                };
                let _ = socket.write_all(response.as_bytes());
            }
        });
        Self { base, requests }
    }

    fn requests(&self) -> Vec<(usize, Value)> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| (request.bytes, request.body.clone()))
            .collect()
    }
}

fn too_long(bytes: usize) -> String {
    let body = json!({"type":"error","error":{
        "type":"invalid_request_error",
        "message":format!("prompt is too long: {} tokens > {} maximum", bytes / 4, CONTEXT_BYTES / 4),
    }})
    .to_string();
    format!(
        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn read_body(socket: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 65536];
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
            return buf[head_end + 4..head_end + 4 + length].to_vec();
        }
    }
}

fn sse(events: &[Value]) -> String {
    let body: String = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect();
    format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{body}")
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

fn answer(text: &str) -> String {
    finished(text_events(text), "end_turn")
}

fn tool_call(id: &str, name: &str, input: Value) -> String {
    let mut events = text_events("Looking.");
    events.push(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}}));
    events.push(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":input.to_string()}}));
    events.push(json!({"type":"content_block_stop","index":1}));
    finished(events, "tool_use")
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "noa-code-context-limits-{}-{}",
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
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn noa_code(
    server: &LimitedAnthropic,
    workspace: &Workspace,
    args: &[&str],
    stdin: &str,
) -> Output {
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
        .current_dir(workspace.repo())
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", &server.base)
        .env("NOA_RESULT", workspace.path("report.txt"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let stdin = stdin.to_owned();
    let writer = std::thread::spawn(move || {
        let _ = input.write_all(stdin.as_bytes());
    });
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    output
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

fn tool_result(request: &Value, id: &str) -> String {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == id)
        .and_then(|block| block["content"].as_str())
        .unwrap_or_else(|| panic!("no tool result {id}"))
        .to_owned()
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
    std::fs::read_to_string(workspace.path("report.txt")).unwrap_or_default()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn oversized_repository(repo: &Path) {
    std::fs::write(
        repo.join("bundle.min.js"),
        format!("var a=\"{}\";\n", "x".repeat(2_000_000)),
    )
    .unwrap();
    let line = format!("needle {}\n", "y".repeat(5_000));
    std::fs::write(repo.join("fixtures.txt"), line.repeat(600)).unwrap();
}

#[test]
fn reading_and_searching_oversized_files_keeps_the_session_within_the_context() {
    let workspace = Workspace::new();
    let repo = workspace.repo();
    oversized_repository(&repo);
    let server = LimitedAnthropic::start(vec![
        tool_call("read", "read", json!({"path":"bundle.min.js"})),
        tool_call(
            "grep",
            "grep",
            json!({"pattern":"needle", "output_mode":"content"}),
        ),
        answer("Inspected both files."),
    ]);
    let session = workspace.path("session.jsonl");
    let output = noa_code(
        &server,
        &workspace,
        &exec_args(
            &repo,
            &["--session", session.to_str().unwrap(), "inspect the files"],
        ),
        "",
    );
    let stderr = stderr(&output);

    assert!(output.status.success(), "{stderr}");
    assert_eq!(report(&workspace), "Inspected both files.");
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests.iter().all(|(bytes, _)| *bytes <= CONTEXT_BYTES),
        "{:?}",
        requests.iter().map(|(bytes, _)| bytes).collect::<Vec<_>>()
    );
    let read = tool_result(&requests[2].1, "read");
    assert!(
        read.contains("bundle.min.js: file exceeds the 256 KiB whole-file limit"),
        "{read:.200}"
    );
    assert!(read.contains("Use offset and limit"), "{read:.200}");
    let grep = tool_result(&requests[2].1, "grep");
    assert!(grep.starts_with("fixtures.txt:1:needle yyy"), "{grep:.200}");
    assert!(grep.contains("narrow the pattern or path"), "{grep:.200}");
}

fn overflowed_session(workspace: &Workspace, server: &LimitedAnthropic) -> (PathBuf, String) {
    let repo = workspace.repo();
    let session = workspace.path("session.jsonl");
    let task = format!(
        "Summarise this build log.\n{}",
        "error: E0599 at src/lib.rs\n".repeat(25_000)
    );
    let output = noa_code(
        server,
        workspace,
        &exec_args(
            &repo,
            &["--session", session.to_str().unwrap(), "--task-file", "-"],
        ),
        &task,
    );
    let stderr = stderr(&output);
    assert!(!output.status.success(), "{stderr}");
    (session, stderr)
}

#[test]
fn a_context_overflow_is_sent_once_and_names_the_way_to_continue() {
    let workspace = Workspace::new();
    let server = LimitedAnthropic::start(Vec::new());
    let (session, stderr) = overflowed_session(&workspace, &server);

    assert_eq!(server.requests().len(), 1);
    assert!(
        stderr.contains("no longer fits in the model's context window"),
        "{stderr}"
    );
    assert!(stderr.contains("prompt is too long"), "{stderr}");
    assert!(stderr.contains("--handoff"), "{stderr}");
    assert!(report(&workspace).contains("/handoff"));

    let resumed = noa_code(
        &server,
        &workspace,
        &[
            "exec",
            "--resume",
            session.to_str().unwrap(),
            "try a short question",
        ],
        "",
    );
    assert!(!resumed.status.success());
    assert!(
        self::stderr(&resumed).contains("nothing was sent"),
        "{}",
        self::stderr(&resumed)
    );
    assert_eq!(server.requests().len(), 1);

    let listed = noa_code(
        &server,
        &workspace,
        &["sessions", workspace.0.to_str().unwrap()],
        "",
    );
    let listed = String::from_utf8_lossy(&listed.stdout);
    assert!(
        listed.contains("context full: continue with --handoff"),
        "{listed}"
    );
}

#[test]
fn a_session_that_outgrew_the_context_continues_after_a_handoff() {
    let workspace = Workspace::new();
    let server = LimitedAnthropic::start(vec![
        tool_call(
            "look",
            "bash",
            json!({"command":"echo checked > checked.txt"}),
        ),
        answer("Continued from the summary."),
        answer("Still here."),
    ]);
    let (session, _) = overflowed_session(&workspace, &server);
    std::fs::OpenOptions::new()
        .append(true)
        .open(&session)
        .unwrap()
        .write_all(b"{\"message\":")
        .unwrap();
    let before = std::fs::read(&session).unwrap();
    let continued = workspace.path("continued.jsonl");

    let output = noa_code(
        &server,
        &workspace,
        &[
            "exec",
            "--resume",
            session.to_str().unwrap(),
            "--handoff",
            "--session",
            continued.to_str().unwrap(),
            "Finish the summary.",
        ],
        "",
    );
    let stderr = stderr(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(report(&workspace), "Continued from the summary.");
    assert!(
        std::fs::read(&session).unwrap() == before,
        "the saved session changed"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.repo().join("checked.txt")).unwrap(),
        "checked\n"
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    let (bytes, first) = &requests[1];
    assert!(*bytes <= CONTEXT_BYTES / 4, "{bytes}");
    assert_eq!(first["messages"].as_array().unwrap().len(), 1);
    let text = &user_texts(first)[0];
    assert!(
        text.contains("<handoff>\nThis conversation continues earlier work"),
        "{text:.300}"
    );
    assert!(text.contains("context window"));
    assert!(text.contains("1. Summarise this build log.\nerror: E0599"));
    assert!(text.contains("more characters]"));
    assert!(
        text.ends_with("</handoff>\n\nFinish the summary."),
        "{}",
        &text[text.len() - 80..]
    );

    let resumed = noa_code(
        &server,
        &workspace,
        &[
            "exec",
            "--resume",
            continued.to_str().unwrap(),
            "One more thing.",
        ],
        "",
    );
    assert!(resumed.status.success(), "{}", self::stderr(&resumed));
    assert_eq!(report(&workspace), "Still here.");
    let last = &server.requests()[3].1;
    assert_eq!(last["messages"].as_array().unwrap().len(), 5);
    assert_eq!(user_texts(last).last().unwrap(), "One more thing.");
}

#[test]
fn the_repl_hands_off_to_a_fresh_context_and_logs_it_to_a_new_file() {
    let workspace = Workspace::new();
    let server = LimitedAnthropic::start(vec![answer("Fresh start.")]);
    let (session, _) = overflowed_session(&workspace, &server);
    let before = std::fs::read(&session).unwrap();

    let output = noa_code(
        &server,
        &workspace,
        &["repl", "--plain", "--resume", session.to_str().unwrap()],
        "/handoff fresh.jsonl\nKeep going.\n",
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{}{stdout}", stderr(&output));
    assert!(stdout.contains("starts a fresh context"), "{stdout}");
    assert!(
        stdout.contains("keeps the earlier history unchanged"),
        "{stdout}"
    );
    assert!(
        std::fs::read(&session).unwrap() == before,
        "the saved session changed"
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    let text = &user_texts(&requests[1].1)[0];
    assert!(text.contains("1. Summarise this build log."));
    assert!(text.ends_with("</handoff>\n\nKeep going."));

    let fresh = workspace.repo().join("fresh.jsonl");
    let exported = noa_code(
        &server,
        &workspace,
        &["export", fresh.to_str().unwrap()],
        "",
    );
    let exported = String::from_utf8_lossy(&exported.stdout);
    assert!(exported.contains("Keep going."), "{exported}");
    assert!(!exported.contains("<handoff>"), "{exported}");
    assert!(exported.contains("Fresh start."), "{exported}");
}
