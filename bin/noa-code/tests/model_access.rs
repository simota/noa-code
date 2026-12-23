use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

struct FakeVertex {
    base: String,
    paths: Arc<Mutex<Vec<String>>>,
}

impl FakeVertex {
    fn start(replies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let paths = Arc::new(Mutex::new(Vec::new()));
        let seen = paths.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let (mut socket, _) = listener.accept().unwrap();
                seen.lock().unwrap().push(read_path(&mut socket));
                let _ = socket.write_all(reply.as_bytes());
            }
        });
        Self { base, paths }
    }

    fn models(&self) -> Vec<String> {
        self.paths
            .lock()
            .unwrap()
            .iter()
            .map(|path| {
                let model = path.rsplit('/').next().unwrap();
                model.split(':').next().unwrap().to_owned()
            })
            .collect()
    }
}

fn read_path(socket: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = socket.read(&mut chunk).unwrap();
        assert!(n > 0, "client closed before sending a full request");
        buf.extend_from_slice(&chunk[..n]);
        let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
        let length: usize = head
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |value| value.trim().parse().unwrap());
        if buf.len() >= head_end + 4 + length {
            return head.split(' ').nth(1).unwrap().to_owned();
        }
    }
}

fn answer(text: &str) -> String {
    let events = [
        json!({"type":"message_start","message":{"usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ];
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

fn refusal(model: &str) -> String {
    let body = json!({"error":{"code":404,"status":"NOT_FOUND","message":format!("Publisher Model `projects/fixture/locations/global/publishers/anthropic/models/{model}` was not found or your project does not have access to it.")}}).to_string();
    format!(
        "HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

struct Workspace(PathBuf);

impl Workspace {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "noa-code-model-access-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        Self(dir)
    }

    fn memory(&self) -> PathBuf {
        self.0.join("home/.local/state/noa-code/model-access.json")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn noa_code(
    server: &FakeVertex,
    workspace: &Workspace,
    env: &[(&str, &str)],
    args: &[&str],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_noa-code"));
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy().into_owned();
        if name.starts_with("NOA")
            || name.starts_with("ANTHROPIC")
            || name.starts_with("OPENAI")
            || name.starts_with("CLAUDE")
            || name.starts_with("VERTEX")
            || name.starts_with("CLOUD_ML")
            || name.starts_with("AWS")
            || name.starts_with("GOOGLE")
        {
            command.env_remove(name);
        }
    }
    let home = workspace.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let repo = workspace.0.join("repo");
    command
        .env("HOME", &home)
        .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("CLAUDE_CODE_USE_VERTEX", "1")
        .env("CLAUDE_CODE_SKIP_VERTEX_AUTH", "1")
        .env("ANTHROPIC_VERTEX_PROJECT_ID", "fixture")
        .env("ANTHROPIC_VERTEX_BASE_URL", &server.base)
        .env("CLOUD_ML_REGION", "global")
        .env("NOA_RESULT", workspace.0.join("report.txt"))
        .envs(env.iter().copied())
        .args([
            "exec",
            "--cwd",
            repo.to_str().unwrap(),
            "--permissions",
            "full",
        ])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn report(workspace: &Workspace) -> String {
    std::fs::read_to_string(workspace.0.join("report.txt")).unwrap_or_default()
}

#[test]
fn startup_check_falls_back_to_an_earlier_version_and_remembers_the_refusal() {
    let workspace = Workspace::new();
    let server = FakeVertex::start(vec![
        refusal("claude-opus-5-5"),
        answer("probe"),
        answer("Answered by the older version."),
        answer("probe"),
        answer("Remembered."),
    ]);
    let output = noa_code(&server, &workspace, &[], &["say hello"]);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert_eq!(report(&workspace), "Answered by the older version.");
    assert!(
        log.contains("Switched to claude-opus-5 because claude-opus-5-5 is not available"),
        "{log}"
    );
    assert_eq!(
        server.models(),
        ["claude-opus-5-5", "claude-opus-5", "claude-opus-5"]
    );
    let memory: Value =
        serde_json::from_str(&std::fs::read_to_string(workspace.memory()).unwrap()).unwrap();
    let refused: Vec<_> = memory["refusals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|refusal| refusal["model"].as_str().unwrap())
        .collect();
    assert_eq!(refused, ["claude-opus-5-5"]);

    let output = noa_code(&server, &workspace, &[], &["say hello"]);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&workspace), "Remembered.");
    assert_eq!(server.models()[3..], ["claude-opus-5", "claude-opus-5"]);
}

#[test]
fn skipping_the_memory_writes_no_refusal_file() {
    let workspace = Workspace::new();
    let server = FakeVertex::start(vec![
        refusal("claude-opus-5-5"),
        answer("probe"),
        answer("No memory."),
    ]);
    let output = noa_code(
        &server,
        &workspace,
        &[("CLAUDE_CODE_SKIP_MODEL_ACCESS_MEMORY", "1")],
        &["say hello"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&workspace), "No memory.");
    assert!(!workspace.memory().exists());
}

#[test]
fn a_session_started_on_a_specific_version_is_not_checked() {
    let workspace = Workspace::new();
    let server = FakeVertex::start(vec![answer("Pinned.")]);
    let output = noa_code(
        &server,
        &workspace,
        &[],
        &["--model", "claude-opus-5-5", "say hello"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(report(&workspace), "Pinned.");
    assert_eq!(server.models(), ["claude-opus-5-5"]);
}

#[test]
fn a_refusal_mid_session_switches_to_an_earlier_version() {
    let workspace = Workspace::new();
    let server = FakeVertex::start(vec![
        answer("probe"),
        refusal("claude-opus-5-5"),
        answer("Switched mid-session."),
    ]);
    let output = noa_code(&server, &workspace, &[], &["say hello"]);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert_eq!(report(&workspace), "Switched mid-session.");
    assert!(
        log.contains("Switched to claude-opus-5 because claude-opus-5-5 is not available"),
        "{log}"
    );
    assert_eq!(
        server.models(),
        ["claude-opus-5-5", "claude-opus-5-5", "claude-opus-5"]
    );
}

#[test]
fn disabling_the_access_fallback_fails_the_refused_request() {
    let workspace = Workspace::new();
    let server = FakeVertex::start(vec![answer("probe"), refusal("claude-opus-5-5")]);
    let output = noa_code(
        &server,
        &workspace,
        &[("CLAUDE_CODE_DISABLE_MODEL_ACCESS_FALLBACK", "1")],
        &["say hello"],
    );
    let log = stderr(&output);
    assert!(!output.status.success(), "{log}");
    assert!(!log.contains("Switched to"), "{log}");
    assert_eq!(server.models(), ["claude-opus-5-5", "claude-opus-5-5"]);
}
