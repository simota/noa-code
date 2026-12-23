use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use noa_code_agent::{MessageLog, Session, SessionConfig};
use noa_code_core::{Block, Message, Provider, Role, ToolOutput};
use noa_code_noa::WorkerFiles;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::time::timeout;

fn exec(listener: &TcpListener, cwd: &Path, args: &[&str]) -> Child {
    let home = cwd.join(".fixture-home");
    std::fs::create_dir_all(&home).unwrap();
    Command::new(env!("CARGO_BIN_EXE_noa-code"))
        .env_clear()
        .env("HOME", &home)
        .env("OPENAI_API_KEY", "fixture-key")
        .env(
            "OPENAI_BASE_URL",
            format!("http://{}", listener.local_addr().unwrap()),
        )
        .env("OPENAI_MODEL", "fixture-model")
        .current_dir(cwd)
        .args(["exec", "--provider", "openai"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn next_request(listener: &TcpListener) -> (Value, TcpStream) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line, "POST /v1/responses HTTP/1.1\r\n");
    let mut length = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    socket
        .write_all(
            b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
        )
        .await
        .unwrap();
    (serde_json::from_slice(&body).unwrap(), socket)
}

async fn event(socket: &mut TcpStream, data: Value) {
    let kind = data["type"].as_str().unwrap();
    socket
        .write_all(format!("event: {kind}\ndata: {data}\n\n").as_bytes())
        .await
        .unwrap();
}

fn message(text: &str) -> Value {
    json!({"id":"msg_1","type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":text,"annotations":[]}]})
}

async fn complete(mut socket: TcpStream, output: Value) {
    event(
        &mut socket,
        json!({"type":"response.completed","response":{
            "id":"resp_fixture","status":"completed","output":output
        }}),
    )
    .await;
}

async fn success(child: Child) -> String {
    let output = child.wait_with_output().await.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[tokio::test]
async fn runtime_language_changes_preserve_the_fixed_prompt_and_tool_prefix() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    fs::write(
        cwd.join("AGENTS.md"),
        "Preserve these shared project instructions.",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    timeout(Duration::from_secs(10), async {
        let mut requests = Vec::new();
        for (language, session) in [("日本語", "first.jsonl"), ("English", "second.jsonl")] {
            let settings = json!({"language":language,"autoMemoryEnabled":false}).to_string();
            let child = exec(
                &listener,
                cwd,
                &[
                    "--trust-project-instructions",
                    "--model",
                    "gpt-6.2-sol",
                    "--settings",
                    &settings,
                    "--session",
                    session,
                    "Answer briefly",
                ],
            );
            let (request, socket) = next_request(&listener).await;
            assert_eq!(request["prompt_cache_options"]["mode"], "implicit");
            let blocks = request["input"][0]["content"].as_array().unwrap();
            assert_eq!(blocks.len(), 2);
            assert!(
                blocks[0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("shared project instructions")
            );
            assert!(blocks[1]["text"].as_str().unwrap().contains(language));
            assert!(
                !request
                    .to_string()
                    .contains("__SYSTEM_PROMPT_DYNAMIC_BOUNDARY__")
            );
            complete(socket, json!([message("Done")])).await;
            success(child).await;
            requests.push(request);
        }
        assert_eq!(requests[0]["tools"], requests[1]["tools"]);
        assert_eq!(
            requests[0]["input"][0]["content"][0],
            requests[1]["input"][0]["content"][0]
        );
        assert_ne!(
            requests[0]["input"][0]["content"][1],
            requests[1]["input"][0]["content"][1]
        );
    })
    .await
    .expect("both runtime language requests must complete");
}

#[tokio::test]
async fn resumed_requests_reuse_the_prefix_and_report_cache_reads_and_writes() {
    let files = WorkerFiles::prepare("").unwrap();
    let path = files.task();
    let cwd = path.parent().unwrap();
    fs::write(
        cwd.join("AGENTS.md"),
        "Keep these repository instructions on resume.",
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first = exec(
        &listener,
        cwd,
        &[
            "--trust-project-instructions",
            "--model",
            "gpt-6.2-sol",
            "--session",
            "work.jsonl",
            "first task",
        ],
    );
    timeout(Duration::from_secs(10), async {
        let (first_request, socket) = next_request(&listener).await;
        assert!(first_request.get("instructions").is_none());
        let prefix = &first_request["input"][0];
        assert_eq!(prefix["role"], "developer");
        assert_eq!(prefix["content"][0]["prompt_cache_breakpoint"]["mode"], "explicit");
        assert!(prefix["content"][0]["text"].as_str().unwrap().contains("Keep these repository instructions on resume."));
        assert_eq!(first_request["prompt_cache_options"], json!({"mode":"implicit"}));
        complete(socket, json!([message("first reply")])).await;
        success(first).await;

        fs::write(cwd.join("AGENTS.md"), "Changed after starting.").unwrap();
        let denied = exec(&listener, cwd, &["--resume", "work.jsonl", "follow-up"]).wait_with_output().await.unwrap();
        assert!(!denied.status.success());
        assert!(String::from_utf8_lossy(&denied.stderr).contains("--trust-project-instructions"));
        let followup = exec(&listener, cwd, &["--trust-project-instructions", "--resume", "work.jsonl", "--usage", "follow-up"]);
        let (second_request, mut socket) = next_request(&listener).await;
        assert_eq!(&second_request["input"][0], prefix);
        let first_history = first_request["input"].as_array().unwrap();
        let next_history = second_request["input"].as_array().unwrap();
        assert_eq!(&next_history[..first_history.len()], first_history);
        assert_eq!(next_history.last().unwrap()["content"], "follow-up");
        event(&mut socket, json!({"type":"response.completed","response":{
            "status":"completed","output":[message("second reply")],"usage":{
                "input_tokens":5200,"output_tokens":37,
                "input_tokens_details":{"cached_tokens":4096,"cache_write_tokens":768}
            }
        }})).await;
        drop(socket);
        let output = followup.wait_with_output().await.unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        let usage: Vec<Value> = stderr.lines().filter_map(|line| line.strip_prefix("usage: "))
            .map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(usage, [json!({"input_tokens":5200,"cache_read_input_tokens":4096,"cache_write_input_tokens":768,"output_tokens":37})]);
        assert!(!String::from_utf8(output.stdout).unwrap().contains("usage:"));
        let fresh = exec(&listener, cwd, &["--resume", "work.jsonl", "--handoff", "continue"]);
        let (request, socket) = next_request(&listener).await;
        assert!(!request.to_string().contains("Keep these repository instructions on resume."));
        assert!(!request.to_string().contains("Changed after starting."));
        complete(socket, json!([message("done")])).await;
        success(fresh).await;
    }).await.expect("initial and resumed model requests must complete");
}

#[tokio::test]
async fn text_is_visible_before_completion_and_is_not_printed_twice() {
    let files = WorkerFiles::prepare("").unwrap();
    let path = files.task();
    let cwd = path.parent().unwrap();
    fs::write(cwd.join("AGENTS.md"), "fixture project instruction marker").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut child = exec(&listener, cwd, &["--session", "work.jsonl", "answer"]);
    timeout(Duration::from_secs(10), async {
        let (request, mut socket) = next_request(&listener).await;
        assert!(
            !request
                .to_string()
                .contains("fixture project instruction marker")
        );
        let early = "応答の途中";
        for (index, delta) in ["応答", "の途中"].into_iter().enumerate() {
            event(
                &mut socket,
                json!({"type":"response.output_text.delta","item_id":"msg_1",
                "output_index":0,"content_index":0,"sequence_number":index+1,"delta":delta}),
            )
            .await;
        }
        let mut displayed = vec![0; early.len()];
        child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut displayed)
            .await
            .unwrap();
        assert_eq!(displayed, early.as_bytes());
        assert!(
            !fs::read_to_string(cwd.join("work.jsonl"))
                .unwrap()
                .contains(early)
        );
        complete(socket, json!([message(early)])).await;
        assert!(success(child).await.trim().is_empty());
        assert!(
            fs::read_to_string(cwd.join("work.jsonl"))
                .unwrap()
                .contains(early)
        );
    })
    .await
    .expect("the CLI must display deltas while the server withholds completion");
}

#[tokio::test]
async fn automatic_review_excludes_the_diff_from_cache_writes_and_reports_usage() {
    let files = WorkerFiles::prepare("").unwrap();
    let path = files.task();
    let cwd = path.parent().unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(cwd)
            .status()
            .unwrap()
            .success()
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = exec(
        &listener,
        cwd,
        &[
            "--model",
            "gpt-6.2-sol",
            "--review",
            "--review-model",
            "gpt-6.2-sol",
            "--usage",
            "task",
        ],
    );
    timeout(Duration::from_secs(10), async {
        let (main_request, socket) = next_request(&listener).await;
        assert_eq!(main_request["prompt_cache_options"], json!({"mode":"implicit"}));
        fs::write(cwd.join("change.txt"), "review this change\n").unwrap();
        complete(socket, json!([message("Review the change.")])).await;

        let (review_request, mut socket) = next_request(&listener).await;
        assert_eq!(review_request["prompt_cache_options"], json!({"mode":"explicit"}));
        let input = review_request["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["role"], "developer");
        assert_eq!(input[0]["content"][0]["prompt_cache_breakpoint"], json!({"mode":"explicit"}));
        let payload: Value = serde_json::from_str(input[1]["content"].as_str().unwrap()).unwrap();
        assert!(payload["diff"].as_str().unwrap().contains("+review this change"));
        event(&mut socket, json!({"type":"response.completed","response":{
            "status":"completed","output":[message(r#"{"findings":[]}"#)],"usage":{
                "input_tokens":2350,"output_tokens":8,
                "input_tokens_details":{"cached_tokens":0,"cache_write_tokens":0}
            }
        }})).await;
        drop(socket);
        let output = child.wait_with_output().await.unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{stderr}");
        let usage: Vec<Value> = stderr.lines().filter_map(|line| line.strip_prefix("usage: "))
            .map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(usage, [json!({"input_tokens":2350,"cache_read_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":8})]);
    }).await.expect("the executing and review requests must both complete");
}

#[tokio::test]
async fn disconnected_calls_are_discarded_and_committed_tool_history_survives_resume() {
    let files = WorkerFiles::prepare("old").unwrap();
    let path = files.task();
    let cwd = path.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = exec(&listener, cwd, &["--session", "work.jsonl", "edit"]);
    timeout(Duration::from_secs(20), async {
        let (original, mut cut) = next_request(&listener).await;
        assert_eq!(original["stream"], true);
        let unfinished = json!({"type":"function_call","id":"fc_unfinished","call_id":"uncommitted",
            "name":"write","arguments":json!({"path":"unexpected","content":"bad"}).to_string()});
        event(&mut cut, json!({"type":"response.output_item.done","output_index":0,
            "sequence_number":1,"item":unfinished})).await;
        drop(cut);

        let (retry, socket) = next_request(&listener).await;
        assert_eq!(retry, original);
        let reasoning = json!({"type":"reasoning","id":"rs_fixture","summary":[],"encrypted_content":"fixture-ciphertext"});
        let args = json!({"path":"task","old":"old","new":"new"}).to_string();
        let call = json!({"type":"function_call","name":"edit","call_id":"confirmed","arguments":args});
        complete(socket, json!([reasoning, call])).await;

        let (followup, socket) = next_request(&listener).await;
        let history = followup["input"].as_array().unwrap();
        assert_eq!(&history[original["input"].as_array().unwrap().len()..], &[
            reasoning, call, json!({"type":"function_call_output","call_id":"confirmed","output":"updated task"})
        ]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert!(!cwd.join("unexpected").exists());
        complete(socket, json!([message("Finished.")])).await;
        assert_eq!(success(child).await.trim(), "Finished.");

        let prefix = fs::read(cwd.join("work.jsonl")).unwrap();
        assert!(!std::str::from_utf8(&prefix).unwrap().contains("uncommitted"));
        let resumed = exec(&listener, cwd, &["--resume", "work.jsonl", "continue"]);
        let (request, socket) = next_request(&listener).await;
        let input = request["input"].as_array().unwrap();
        assert!(input.starts_with(history));
        assert_eq!(input[history.len()..], [
            json!({"role":"assistant","content":"Finished."}), json!({"role":"user","content":"continue"})
        ]);
        complete(socket, json!([message("Resumed.")])).await;
        assert_eq!(success(resumed).await.trim(), "Resumed.");
        assert!(fs::read(cwd.join("work.jsonl")).unwrap().starts_with(&prefix));
    }).await.expect("the CLI must retry the interrupted stream and complete both turns");
}

#[tokio::test]
async fn a_partial_tool_batch_replays_as_ordered_openai_function_outputs() {
    let files = WorkerFiles::prepare("").unwrap();
    let path = files.task();
    let cwd = path.parent().unwrap();
    let session_path = cwd.join("work.jsonl");
    let mut journal = Session::create(
        &session_path,
        SessionConfig {
            cwd: cwd.canonicalize().unwrap(),
            provider: "openai".into(),
            model: "fixture-model".into(),
            effort: "low".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "fixture instructions".into(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("original task".into())],
            },
            None,
        )
        .unwrap();
    let reasoning = json!({"type":"reasoning","id":"rs_fixture","summary":[],"encrypted_content":"fixture-ciphertext"});
    let mut blocks = vec![Block::Opaque {
        provider: Provider::OpenAi,
        raw: reasoning.clone(),
    }];
    for id in ["started", "failed", "queued"] {
        blocks.push(Block::ToolCall {
            id: id.into(),
            name: "write".into(),
            input: json!({"path":id,"content":"must not be written"}),
        });
    }
    journal
        .begin_tool_batch(&Message {
            role: Role::Assistant,
            blocks,
        })
        .unwrap();
    journal.dispatch_tools(&[1]).unwrap();
    journal
        .record_tool_result(1, &ToolOutput::error("confirmed error"))
        .unwrap();
    journal.dispatch_tools(&[0]).unwrap();
    drop(journal);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let child = exec(&listener, cwd, &["--resume", "work.jsonl"]);
    timeout(Duration::from_secs(10), async {
        let (request, socket) = next_request(&listener).await;
        let history = request["input"].as_array().unwrap();
        assert_eq!(history[1], reasoning);
        assert_eq!(history[2..5].iter().map(|call| call["call_id"].as_str().unwrap()).collect::<Vec<_>>(), ["started", "failed", "queued"]);
        let outputs = &history[5..];
        assert_eq!(outputs.len(), 3);
        assert_eq!(outputs[0]["call_id"], "started");
        assert!(outputs[0]["output"].as_str().unwrap().contains("effects are unknown"));
        assert_eq!(outputs[1], json!({"type":"function_call_output", "call_id":"failed", "output":"Tool error: confirmed error"}));
        assert_eq!(outputs[2], json!({"type":"function_call_output", "call_id":"queued", "output":"Tool error: Tool call was not started."}));
        complete(socket, json!([message("Continued.")])).await;
        assert_eq!(success(child).await.trim(), "Continued.");
        for id in ["started", "failed", "queued"] {
            assert!(!cwd.join(id).exists());
        }
    }).await.expect("the CLI must send the recovered tool batch and continue");
}
