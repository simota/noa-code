use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use noa_code_noa::WorkerFiles;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::time::timeout;

fn cli(server: &TcpListener, cwd: &Path) -> Command {
    let base = format!("http://{}", server.local_addr().unwrap());
    let home = cwd.join(".fixture-home");
    std::fs::create_dir_all(&home).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_noa-code"));
    command
        .env_clear()
        .env("HOME", &home)
        .env("TYPESAFE_API_KEY", "synthetic-jev-bearer")
        .env("TYPESAFE_BASE_URL", &base)
        .env("TYPESAFE_MODEL", "jev-fixture")
        .env("OPENAI_API_KEY", "synthetic-openai-key")
        .env("OPENAI_BASE_URL", &base)
        .env("OPENAI_MODEL", "openai-fixture")
        .env("ANTHROPIC_API_KEY", "synthetic-anthropic-key")
        .env("ANTHROPIC_BASE_URL", &base)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn receive(listener: &TcpListener, path: &str) -> (Value, TcpStream) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line, format!("POST {path} HTTP/1.1\r\n"));
    let mut length = None;
    let mut authorization = None;
    loop {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = Some(value.trim().parse::<usize>().unwrap());
            }
            if name.eq_ignore_ascii_case("authorization") {
                authorization = Some(value.trim().to_owned());
            }
        }
    }
    if path == "/v1/systemone" {
        assert_eq!(
            authorization.as_deref(),
            Some("Bearer synthetic-jev-bearer")
        );
    }
    let mut body = vec![0; length.unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    (serde_json::from_slice(&body).unwrap(), socket)
}

async fn reply(mut socket: TcpStream, status: &str, content_type: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len(),
    );
    socket.write_all(response.as_bytes()).await.unwrap();
}

async fn classify(server: &TcpListener, task: &str, label: &str) {
    let (request, socket) = receive(server, "/v1/systemone").await;
    assert_eq!(request["model"], "jev-fixture");
    assert_eq!(request["state"], task);
    assert_eq!(request["questions"]["task_difficulty"]["type"], "choice");
    let response = json!({"model":"jev-fixture","answers":{"task_difficulty":{
        "type":"choice","choice":label,"confidence":1.0,"probabilities":{(label):1.0}
    }}});
    reply(socket, "200 OK", "application/json", &response.to_string()).await;
}

async fn openai(server: &TcpListener, task: &str, model: &str) -> Value {
    let (request, socket) = receive(server, "/v1/responses").await;
    assert_eq!(request["model"], model);
    assert_eq!(request["reasoning"]["effort"], "low");
    assert!(request["input"].to_string().contains(task));
    let output = json!({"type":"response.completed","response":{"status":"completed","output":[
        {"type":"message","content":[{"type":"output_text","text":"OpenAI finished."}]}
    ]}});
    reply(
        socket,
        "200 OK",
        "text/event-stream",
        &format!("data: {output}\n\n"),
    )
    .await;
    request
}

async fn anthropic(server: &TcpListener, model: &str, effort: &str) {
    let (request, socket) = receive(server, "/v1/messages").await;
    assert_eq!(request["model"], model);
    assert_eq!(request["output_config"]["effort"], effort);
    let body = [
        json!({"type":"message_start","message":{"usage":{}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Claude finished."}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ].into_iter().map(|event| format!("data: {event}\n\n")).collect::<String>();
    reply(socket, "200 OK", "text/event-stream", &body).await;
}

async fn success(child: Child, expected: &str) -> String {
    let output = child.wait_with_output().await.unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{stderr}");
    assert!(String::from_utf8(output.stdout).unwrap().contains(expected));
    stderr
}

#[tokio::test]
async fn a_private_jev_key_enables_routing_unless_the_user_opts_out() {
    use std::os::unix::fs::OpenOptionsExt;

    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let config = cwd.join(".fixture-home/.config/noa-code");
    std::fs::create_dir_all(&config).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(config.join("env"))
        .unwrap();
    std::io::Write::write_all(&mut file, b"TYPESAFE_API_KEY=synthetic-jev-bearer\n").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let task = "Fix a bounded parser bug";
    timeout(Duration::from_secs(10), async {
        let routed = cli(&listener, cwd)
            .env_remove("TYPESAFE_API_KEY")
            .args(["-p", task])
            .spawn()
            .unwrap();
        classify(&listener, task, "standard").await;
        anthropic(&listener, "claude-sonnet-5-5", "medium").await;
        success(routed, "Claude finished.").await;

        let direct = cli(&listener, cwd)
            .env_remove("TYPESAFE_API_KEY")
            .args(["-p", "--no-auto-route", task])
            .spawn()
            .unwrap();
        anthropic(&listener, "claude-opus-5-5", "medium").await;
        assert!(
            !success(direct, "Claude finished.")
                .await
                .contains("Jev routing")
        );
    })
    .await
    .unwrap();
}

fn standard_profile_path(cwd: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::OpenOptionsExt;
    let config = cwd.join(".fixture-home/.config/noa-code");
    std::fs::create_dir_all(&config).unwrap();
    let path = config.join("routing-anthropic-standard.json");
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    path
}

#[tokio::test]
async fn measured_routes_match_effective_effort_for_both_models() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let path = standard_profile_path(cwd);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = "claude-sonnet-5-5";
    let candidate = "claude-haiku-5-5";
    let task = "Fix a parser bug";
    timeout(Duration::from_secs(20), async {
        for (settings, measured, expected, effort) in [
            (json!({"maxEffortLevel":"low"}), "medium", base, "low"),
            (json!({"maxEffortLevel":"low"}), "low", candidate, "low"),
            (
                json!({"modelSettings":{(candidate):{"maxEffortLevel":"low"}}}),
                "medium",
                base,
                "medium",
            ),
        ] {
            let profile = json!({"schema_version":1,"level":"standard","provider":"anthropic",
            "effort":measured,"tasks":["repair"],"trials":3,"models":{
                (base):{"passed":3,"mean_ms":20,"usd_per_success":0.02},
                (candidate):{"passed":3,"mean_ms":10,"usd_per_success":0.01}
            }});
            std::fs::write(&path, profile.to_string()).unwrap();
            let child = cli(&listener, cwd)
                .args(["-p", "--settings", &settings.to_string(), task])
                .spawn()
                .unwrap();
            classify(&listener, task, "standard").await;
            anthropic(&listener, expected, effort).await;
            let diagnostics = success(child, "Claude finished.").await;
            assert!(
                diagnostics.contains(&format!("{expected} ({effort})")),
                "{diagnostics}"
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn matched_measurements_respect_overrides_and_require_enough_trials() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let path = standard_profile_path(cwd);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let task = "Fix a parser bug";
    let base = "claude-sonnet-5-5";
    let candidate = "claude-haiku-5-5";
    timeout(Duration::from_secs(20), async {
        for (trials, pinned, passed, cost, time, expected, reason) in [
            (3, false, 3, 0.01, 30, candidate, "lower cost per success"),
            (3, false, 3, 0.02, 10, candidate, "lower mean latency"),
            (3, false, 2, 0.01, 10, base, "no eligible improvement"),
            (3, false, 3, 0.02, 20, base, "no eligible improvement"),
            (2, false, 2, 0.01, 10, base, "insufficient"),
            (3, true, 3, 0.01, 10, base, "Jev routing"),
        ] {
            let profile = json!({"schema_version":1,"level":"standard","provider":"anthropic",
            "effort":"medium","tasks":["repair"],"trials":trials,"models":{
                (base):{"passed":trials,"mean_ms":20,"usd_per_success":0.02},
                (candidate):{"passed":passed,"mean_ms":time,"usd_per_success":cost},
                "claude-fable-5":{"passed":trials,"mean_ms":1,"usd_per_success":0.001}
            }});
            std::fs::write(&path, profile.to_string()).unwrap();
            let mut cmd = cli(&listener, cwd);
            if pinned {
                cmd.env("NOA_CODE_ROUTE_STANDARD_MODEL", base);
            }
            let child = cmd.args(["-p", task]).spawn().unwrap();
            classify(&listener, task, "standard").await;
            anthropic(&listener, expected, "medium").await;
            let diagnostics = success(child, "Claude finished.").await;
            assert!(diagnostics.contains(reason), "{diagnostics}");
            assert!(!diagnostics.contains("claude-fable"));
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn personal_settings_prefer_noa_and_yield_to_automatic_routing() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let task = "Explain a setting";
    timeout(Duration::from_secs(15), async {
        for (dir, model) in [
            (".claude", "claude-opus-5-5"),
            (".noa-code", "claude-sonnet-5-5"),
        ] {
            let config = cwd.join(".fixture-home").join(dir);
            std::fs::create_dir_all(&config).unwrap();
            std::fs::write(
                config.join("settings.json"),
                json!({"model":model}).to_string(),
            )
            .unwrap();
            let direct = cli(&listener, cwd)
                .args(["-p", "--no-auto-route", task])
                .spawn()
                .unwrap();
            anthropic(&listener, model, "medium").await;
            success(direct, "Claude finished.").await;

            let routed = cli(&listener, cwd)
                .current_dir(cwd.join(".fixture-home"))
                .args(["-p", task])
                .spawn()
                .unwrap();
            classify(&listener, task, "light").await;
            openai(&listener, task, "openai-fixture").await;
            success(routed, "OpenAI finished.").await;
        }
        let explicit = cli(&listener, cwd)
            .args(["-p", "--settings", r#"{"model":"opus"}"#, task])
            .spawn()
            .unwrap();
        anthropic(&listener, "claude-opus-5-5", "medium").await;
        success(explicit, "Claude finished.").await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn light_tasks_use_openai_and_saved_conversations_keep_the_selected_model() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let task = "既知の設定項目を説明して";
    timeout(Duration::from_secs(10), async {
        let child = cli(&listener, cwd)
            .args(["exec", "--session", "saved.jsonl", task])
            .spawn()
            .unwrap();
        classify(&listener, task, "light").await;
        openai(&listener, task, "openai-fixture").await;
        let diagnostics = success(child, "OpenAI finished.").await;
        assert!(diagnostics.contains("light -> openai / openai-fixture (low)"));
        let saved = std::fs::read_to_string(cwd.join("saved.jsonl")).unwrap();
        let header: Value = serde_json::from_str(saved.lines().next().unwrap()).unwrap();
        assert_eq!(header["provider"], "openai");
        assert_eq!(header["model"], "openai-fixture");
        assert_eq!(header["effort"], "low");
        assert!(!saved.contains("synthetic-jev"));

        let child = cli(&listener, cwd)
            .env("OPENAI_MODEL", "different-default")
            .args(["exec", "--resume", "saved.jsonl", "--auto-route", "next"])
            .spawn()
            .unwrap();
        let request = openai(&listener, "next", "openai-fixture").await;
        assert!(request["input"].to_string().contains("OpenAI finished."));
        assert!(
            !success(child, "OpenAI finished.")
                .await
                .contains("Jev routing")
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn interactive_routing_happens_once_and_honors_the_configured_claude_model() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    timeout(Duration::from_secs(10), async {
        let mut child = cli(&listener, cwd)
            .env("NOA_CODE_ROUTE_STANDARD_MODEL", "claude-fixture-standard")
            .args(["repl", "--plain"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"Fix a bounded parser bug\nFollow up\n/exit\n")
            .await
            .unwrap();
        classify(&listener, "Fix a bounded parser bug", "standard").await;
        anthropic(&listener, "claude-fixture-standard", "medium").await;
        anthropic(&listener, "claude-fixture-standard", "medium").await;
        assert!(
            success(child, "Claude finished.")
                .await
                .contains("standard -> anthropic / claude-fixture-standard (medium)")
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn claude_keeps_opus_without_jev_and_routes_new_tasks_by_difficulty() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    timeout(Duration::from_secs(10), async {
        let default = cli(&listener, cwd)
            .env_remove("TYPESAFE_API_KEY")
            .args(["exec", "--provider", "anthropic", "Explain this setting"])
            .spawn()
            .unwrap();
        anthropic(&listener, "claude-opus-5-5", "medium").await;
        assert!(
            !success(default, "Claude finished.")
                .await
                .contains("Jev routing")
        );

        for (task, label, model, effort) in [
            (
                "Explain this known setting",
                "light",
                "claude-haiku-5-5",
                "low",
            ),
            (
                "Fix a bounded parser bug",
                "standard",
                "claude-sonnet-5-5",
                "medium",
            ),
            (
                "Design and verify a storage migration",
                "heavy",
                "claude-opus-5-5",
                "high",
            ),
            ("Fix it", "unclear", "claude-opus-5-5", "high"),
        ] {
            let child = cli(&listener, cwd)
                .env_remove("OPENAI_API_KEY")
                .env("NOA_CODE_ROUTE_LIGHT_MODEL", "openai-fixture-light")
                .env("NOA_CODE_ROUTE_STANDARD_MODEL", "claude-fable-5-2")
                .args(["exec", "--provider", "anthropic", task])
                .spawn()
                .unwrap();
            classify(&listener, task, label).await;
            anthropic(&listener, model, effort).await;
            success(child, "Claude finished.").await;
        }

        let task = "Fix a bounded parser bug";
        let child = cli(&listener, cwd)
            .args(["exec", "--auto-route", task])
            .spawn()
            .unwrap();
        classify(&listener, task, "standard").await;
        anthropic(&listener, "claude-sonnet-5-5", "medium").await;
        success(child, "Claude finished.").await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn heavy_unknown_and_unavailable_choices_use_the_high_claude_route() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let task = "Plan and verify a storage migration";
    timeout(Duration::from_secs(15), async {
        for (label, reason) in [
            ("heavy", "heavy -> anthropic"),
            ("unclear", "could not estimate"),
            ("arbitrary-model", "unknown task difficulty label"),
            ("light", "light route is unavailable"),
        ] {
            let child = cli(&listener, cwd)
                .env_remove("OPENAI_API_KEY")
                .args(["exec", "--auto-route", task])
                .spawn()
                .unwrap();
            classify(&listener, task, label).await;
            anthropic(&listener, noa_code_anthropic::DEFAULT_MODEL, "high").await;
            assert!(success(child, "Claude finished.").await.contains(reason));
        }
        let child = cli(&listener, cwd)
            .args(["exec", "--auto-route", task])
            .spawn()
            .unwrap();
        let (_, socket) = receive(&listener, "/v1/systemone").await;
        reply(
            socket,
            "503 Unavailable",
            "application/json",
            "synthetic-jev-bearer",
        )
        .await;
        anthropic(&listener, noa_code_anthropic::DEFAULT_MODEL, "high").await;
        let stderr = success(child, "Claude finished.").await;
        assert!(stderr.contains("Jev returned HTTP 503"));
        assert!(!stderr.contains("synthetic-jev-bearer"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn task_file_markup_is_sent_verbatim_to_jev() {
    let task = "Explain this example:\n\n<selected_skill name=\"example\">\nLiteral markup\n</selected_skill>\n";
    let files = WorkerFiles::prepare(task).unwrap();
    let path = files.task();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    timeout(Duration::from_secs(10), async {
        let child = cli(&listener, path.parent().unwrap())
            .args(["exec", "--auto-route", "--task-file"])
            .arg(&path)
            .spawn()
            .unwrap();
        classify(&listener, task, "standard").await;
        anthropic(&listener, "claude-sonnet-5-5", "medium").await;
        success(child, "Claude finished.").await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn an_explicit_effort_overrides_the_route_effort_without_disabling_model_selection() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let task = "Choose a model for this standard task";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    timeout(Duration::from_secs(10), async {
        let child = cli(&listener, task_file.parent().unwrap())
            .args(["exec", "--auto-route", "--effort", "low", task])
            .spawn()
            .unwrap();
        classify(&listener, task, "standard").await;
        anthropic(&listener, "claude-sonnet-5-5", "low").await;
        let stderr = success(child, "Claude finished.").await;
        assert!(stderr.contains("standard -> anthropic / claude-sonnet-5-5 (low)"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn explicit_model_settings_bypass_classification() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    timeout(Duration::from_secs(10), async {
        let child = cli(&listener, cwd)
            .args([
                "exec",
                "--auto-route",
                "--provider",
                "anthropic",
                "--model",
                "explicit-claude",
                "--effort",
                "low",
                "Use this exact model",
            ])
            .spawn()
            .unwrap();
        anthropic(&listener, "explicit-claude", "low").await;
        assert!(
            !success(child, "Claude finished.")
                .await
                .contains("Jev routing")
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn automatic_selection_keeps_astra_and_fable_out_of_provider_requests() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    timeout(Duration::from_secs(10), async {
        let task = "Look up a configuration key";
        let child = cli(&listener, cwd)
            .env("OPENAI_MODEL", "gpt-6-astra")
            .env(
                "NOA_CODE_ROUTE_LIGHT_MODEL",
                "openai/GPT-6.2-ASTRA-2026-11-17",
            )
            .args(["exec", "--auto-route", task])
            .spawn()
            .unwrap();
        classify(&listener, task, "light").await;
        openai(&listener, task, "gpt-6.2-sol").await;
        success(child, "OpenAI finished.").await;

        let task = "Plan and verify a storage migration";
        let child = cli(&listener, cwd)
            .env("NOA_CODE_ROUTE_HEAVY_MODEL", "anthropic/claude-fable-5.2")
            .args(["exec", "--auto-route", task])
            .spawn()
            .unwrap();
        classify(&listener, task, "heavy").await;
        anthropic(&listener, noa_code_anthropic::DEFAULT_MODEL, "high").await;
        success(child, "Claude finished.").await;

        let child = cli(&listener, cwd)
            .env("OPENAI_MODEL", "gpt-6.2-astra")
            .args([
                "exec",
                "--no-auto-route",
                "--provider",
                "openai",
                "--effort",
                "low",
                "ordinary OpenAI task",
            ])
            .spawn()
            .unwrap();
        openai(&listener, "ordinary OpenAI task", "gpt-6.2-sol").await;
        success(child, "OpenAI finished.").await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_premium_model_requires_opt_in_when_resuming_a_saved_session() {
    let files = WorkerFiles::prepare("").unwrap();
    let task_file = files.task();
    let cwd = task_file.parent().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = "gpt-6.2-astra";
    timeout(Duration::from_secs(10), async {
        let child = cli(&listener, cwd)
            .args([
                "exec",
                "--provider",
                "openai",
                "--model",
                model,
                "--effort",
                "low",
                "--session",
                "premium.jsonl",
                "explicit premium task",
            ])
            .spawn()
            .unwrap();
        openai(&listener, "explicit premium task", model).await;
        success(child, "OpenAI finished.").await;

        let replay = cli(&listener, cwd)
            .env_remove("OPENAI_API_KEY")
            .args(["exec", "--resume", "premium.jsonl"])
            .spawn()
            .unwrap();
        success(replay, "OpenAI finished.").await;

        let before = std::fs::read(cwd.join("premium.jsonl")).unwrap();
        let blocked = cli(&listener, cwd)
            .args(["exec", "--resume", "premium.jsonl", "next"])
            .output()
            .await
            .unwrap();
        assert!(!blocked.status.success());
        assert!(
            String::from_utf8(blocked.stderr)
                .unwrap()
                .contains("resume with --model gpt-6.2-astra to opt in")
        );
        assert_eq!(std::fs::read(cwd.join("premium.jsonl")).unwrap(), before);

        let child = cli(&listener, cwd)
            .args([
                "exec",
                "--resume",
                "premium.jsonl",
                "--model",
                model,
                "next",
            ])
            .spawn()
            .unwrap();
        openai(&listener, "next", model).await;
        success(child, "OpenAI finished.").await;
    })
    .await
    .unwrap();
}
