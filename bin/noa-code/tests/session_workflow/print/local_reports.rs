use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn print_init_reports_connection_metadata_without_loading_helper_keys() {
    let workspace = Workspace::new();
    let cases = [
        (
            [
                (
                    "ANTHROPIC_BASE_URL",
                    "https://api.anthropic.com:443/subpath",
                ),
                ("ANTHROPIC_AUTH_TOKEN", "sdk-synthetic-value"),
            ],
            "{}",
            "none",
            true,
        ),
        (
            [
                ("ANTHROPIC_BASE_URL", "https://api.anthropic.com:8443"),
                ("ANTHROPIC_API_KEY", "sdk-synthetic-value"),
            ],
            "{}",
            "ANTHROPIC_API_KEY",
            false,
        ),
        (
            [
                ("ANTHROPIC_BASE_URL", "http://localhost:9"),
                ("ANTHROPIC_CUSTOM_HEADERS", "X-Api-Key: sdk-synthetic-value"),
            ],
            "{}",
            "none",
            false,
        ),
        (
            [
                ("ANTHROPIC_BASE_URL", "http://localhost:9"),
                ("ANTHROPIC_AUTH_TOKEN", "sdk-synthetic-value"),
            ],
            r#"{"apiKeyHelper":"touch helper-ran; printf sdk-synthetic-value"}"#,
            "apiKeyHelper",
            false,
        ),
        (
            [
                ("ANTHROPIC_BASE_URL", "http://localhost:9"),
                ("ANTHROPIC_API_KEY", "sdk-synthetic-value"),
            ],
            r#"{"env":{"ANTHROPIC_API_KEY":""}}"#,
            "none",
            false,
        ),
        (
            [
                (
                    "ANTHROPIC_BASE_URL",
                    "https://api.anthropic.com.example.invalid",
                ),
                ("ANTHROPIC_AUTH_TOKEN", "sdk-synthetic-value"),
            ],
            r#"{"env":{"ANTHROPIC_API_KEY":"sdk-synthetic-value"}}"#,
            "ANTHROPIC_API_KEY",
            false,
        ),
    ];
    for (environment, settings, source, first_party) in cases {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("HOME", &workspace.0)
            .env("XDG_CONFIG_HOME", &workspace.0)
            .envs(environment)
            .args([
                "-p",
                "--no-session-persistence",
                "--output-format",
                "stream-json",
                "--verbose",
                "--settings",
                settings,
                "/context",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success());
        let (stdout, stderr) = text(&output);
        assert!(!stdout.contains("sdk-synthetic-value"));
        assert!(!stderr.contains("sdk-synthetic-value"));
        let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
        assert_eq!(init["subtype"], "init");
        assert_eq!(init["apiKeySource"], source);
        assert_eq!(init["served_by_anthropic"], first_party);
        assert!(!workspace.path("helper-ran").exists());
    }
}

#[test]
fn print_context_emits_a_local_report_before_opening_a_provider() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "stream-json",
            "--verbose",
            "/context all",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, _) = text(&output);
    let frames = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(frames[0]["subtype"], "init");
    assert_eq!(frames[1]["context_usage"]["active_messages"], 0);
    assert!(frames[1]["context_usage"]["input_tokens"].is_null());
    let result = &frames[2];
    assert_eq!(result["local_command"], "context");
    assert_eq!(result["num_turns"], 0);
    assert!(result["result"].as_str().unwrap().contains("Context usage"));
}

#[test]
fn print_side_questions_are_reported_locally() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "json",
            "/btw what did we decide?",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["num_turns"], 0);
    assert_eq!(
        result["result"],
        "/btw isn't available in this environment."
    );
}

#[test]
fn print_status_returns_the_interactive_only_notice_without_a_model() {
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let notice = "/status isn't available in this environment.";
    let output = noa_code(None, &["-p", "--cwd", cwd, "/status"], "");
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(text(&output).0, format!("{notice}\n"));

    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            cwd,
            "--output-format",
            "json",
            "/status settings",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["subtype"], "success");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["num_turns"], 0);
    assert_eq!(result["result"], notice);
}

#[test]
fn sdk_reports_unavailable_headless_commands_as_synthetic_messages() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(&workspace, &[]);
    for (command, notice) in [
        ("/status", "/status isn't available in this environment."),
        (
            "/keybindings",
            "/keybindings isn't available in this environment.",
        ),
        ("/copy 2", "/copy isn't available in this environment."),
        (
            "/hooks PreToolUse",
            "/hooks isn't available in this environment.",
        ),
        (
            "/memory project",
            "/memory isn't available in this environment.",
        ),
    ] {
        stream.send(json!({"type":"user","message":{"role":"user","content":command}}));
        let assistant = stream.until("assistant");
        assert_eq!(
            assistant["local_command_outcome"],
            json!({"kind":"unavailable_headless"})
        );
        assert_eq!(
            assistant["local_command_source"],
            format!("<local-command-stdout>{notice}</local-command-stdout>")
        );
        assert_eq!(assistant["message"]["model"], "<synthetic>");
        assert_eq!(assistant["message"]["content"][0]["text"], notice);
        let result = stream.until("result");
        assert_eq!(result["subtype"], "success");
        assert_eq!(result["num_turns"], 0);
        assert_eq!(result["result"], notice);
    }
    stream.finish();
}

#[test]
fn interactive_hook_browser_lists_events_sources_and_full_commands() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"hooks":{"PreToolUse":[{"matcher":"Read","hooks":[
            {"type":"command","command":"touch personal-hook-marker"}
        ]}]}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        json!({"hooks":{
            "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"touch project-hook-marker"}]}],
            "UserPromptSubmit":[{"hooks":[{"type":"command","command":"touch prompt-hook-marker"}]}]
        }})
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence_with_stdout(
        command(),
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/hooks\r"),
            ("PreToolUse · Project settings", "\x1b[B\r"),
            ("touch project-hook-marker", "\x1b"),
            ("All events", "\x1b[A\r"),
            ("DirectoryAdded · 0", "\x1b"),
            ("All events", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("User settings"), "{screen}");
    assert!(screen.contains(".claude/settings.json"), "{screen}");
    assert!(screen.contains("Matcher Bash"), "{screen}");
    assert!(!screen.contains("Model request failed"), "{screen}");
    let disabled = terminal_sequence_with_stdout(
        command(),
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ],
        &[
            ("Enter send", "/hooks\r"),
            ("3 configured hooks off", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, disabled_screen) = text(&disabled);
    assert!(disabled.status.success(), "{disabled_screen}");
    assert!(
        !disabled_screen.contains("touch project-hook-marker"),
        "{disabled_screen}"
    );
    for marker in [
        "personal-hook-marker",
        "project-hook-marker",
        "prompt-hook-marker",
    ] {
        assert!(!workspace.path(marker).exists(), "{marker}");
    }
}

#[test]
fn print_copy_returns_the_interactive_only_notice_without_a_model() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "json",
            "/copy 2",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["num_turns"], 0);
    assert_eq!(
        result["result"],
        "/copy isn't available in this environment."
    );
}

#[test]
fn side_questions_share_their_own_history_without_changing_the_main_session() {
    let workspace = Workspace::new();
    let journal = workspace.path("side.jsonl");
    let server = FakeAnthropic::answering(&[
        "Primary answer.",
        "Side answer one.",
        "Side answer two.",
        "Primary follow-up.",
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "--plain",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--session",
            journal.to_str().unwrap(),
        ],
        "primary task\n/btw side question one\n/btw side question two\n/btw\nnext primary task\n",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(text(&output).0.matches("Side answer two.").count(), 2);
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert!(requests[1]["tools"].as_array().is_none_or(Vec::is_empty));
    assert!(user_texts(&requests[1])[0].ends_with("primary task"));
    assert!(user_texts(&requests[2]).contains(&"Earlier side question: side question one".into()));
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("Side answer one.")
    );
    assert!(!requests[3]["messages"].to_string().contains("Side answer"));
    let records = std::fs::read_to_string(&journal).unwrap();
    assert!(records.contains("Primary answer."));
    assert!(!records.contains("Side answer"));
    assert!(!records.contains("side question"));
}

#[test]
fn color_print_is_local_and_saved_under_the_reported_session_id() {
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let run = |args: &[&str]| noa_code_in_state(None, args, "", None, Some(&workspace.0));
    let result = run(&["-p", "--cwd", cwd, "--output-format", "json", "/color BLUE"]);
    let reply: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        reply["result"],
        "Session color set to: blue",
        "{}",
        text(&result).1
    );
    assert_eq!(reply["local_command"], "color");
    assert_eq!(reply["num_turns"], 0);
    let id = reply["session_id"].as_str().unwrap();
    let path = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.context.color.as_deref(), Some("blue"));
    assert!(saved.messages.is_empty());
    let before = std::fs::read(&path).unwrap();
    let reset = run(&["-p", "--cwd", cwd, "--resume", id, "/color reset"]);
    assert!(reset.status.success(), "{}", text(&reset).1);
    assert_eq!(text(&reset).0.trim(), "Session color reset to default");
    assert_eq!(
        noa_code_agent::Session::read(&path).unwrap().context.color,
        None
    );
    assert!(std::fs::read(&path).unwrap().starts_with(&before));
}

#[test]
fn streamed_color_changes_are_local_and_an_invalid_color_preserves_the_last_choice() {
    let workspace = Workspace::new();
    let stdin = ["/color", "/color cyan", "/color teal"].map(|content| {
        json!({"type":"user", "message":{"role":"user","content":content}}).to_string()
    });
    let output = noa_code_in_state(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ],
        &stdin.join("\n"),
        None,
        Some(&workspace.0),
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let replies: Vec<Value> = text(&output)
        .0
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|value| value["type"] == "result")
        .collect();
    let [random, chosen, invalid] = replies.as_slice() else {
        panic!("expected three local results, got {replies:?}");
    };
    let randomly_chosen = random["result"]
        .as_str()
        .unwrap()
        .strip_prefix("Session color set to: ")
        .unwrap();
    assert!(
        [
            "red", "blue", "green", "yellow", "purple", "orange", "pink", "cyan"
        ]
        .contains(&randomly_chosen)
    );
    assert_eq!(chosen["result"], "Session color set to: cyan");
    assert!(
        invalid["result"]
            .as_str()
            .unwrap()
            .contains("\"teal\" isn't an available color")
    );
    let id = chosen["session_id"].as_str().unwrap();
    assert!(replies.iter().all(|reply| {
        reply["session_id"] == id && reply["num_turns"] == 0 && reply["local_command"] == "color"
    }));
    let path = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.context.color.as_deref(), Some("cyan"));
    assert!(saved.messages.is_empty());
}
