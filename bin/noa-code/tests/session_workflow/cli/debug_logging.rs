use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::process::Stdio;

#[test]
fn debug_skill_enables_logging_mid_session_and_uses_the_log_to_diagnose() {
    let workspace = Workspace::new();
    let log = workspace.path("session-debug.log");
    let settings = workspace.path("diagnostic-settings.json");
    std::fs::write(&settings, r#"{"model":"sonnet"}"#).unwrap();
    let server = FakeAnthropic::serving(vec![
        reply("First answer", "end_turn"),
        tool_batch([("read-log", "read", json!({"path":log}))]),
        reply("Read the diagnostic evidence", "end_turn"),
        reply("Follow-up answer", "end_turn"),
    ]);
    let child = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_DEBUG_LOGS_DIR", &log)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--settings",
        ])
        .arg(&settings)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(child);
    let send_prompt = |stream: &mut PrintStream, prompt: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
    };
    send_prompt(&mut stream, "First prompt");
    assert_eq!(stream.until("result")["result"], "First answer");
    assert!(!log.exists());

    send_prompt(&mut stream, "/debug Inspect the fixture failure");
    assert_eq!(
        stream.until("result")["result"],
        "Read the diagnostic evidence"
    );
    send_prompt(&mut stream, "Follow up");
    assert_eq!(stream.until("result")["result"], "Follow-up answer");
    stream.finish();

    let requests = server.requests();
    let selected = requests[1]["messages"].to_string();
    assert!(
        selected.contains("selected_skill name=\\\"debug\\\""),
        "{selected}"
    );
    assert!(selected.contains("Inspect the fixture failure"));
    assert!(selected.contains(log.to_str().unwrap()));
    assert!(selected.contains(settings.to_str().unwrap()));
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("Debug logging enabled for this session")
    );
    let debug = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        debug
            .matches("Debug logging enabled for this session")
            .count(),
        1
    );
    assert_eq!(
        debug.matches("[api] Model request started").count(),
        3,
        "{debug}"
    );
    assert!(!debug.contains("Inspect the fixture failure"), "{debug}");
}

#[test]
fn debug_skill_respects_slash_command_and_bundled_skill_settings() {
    let workspace = Workspace::new();
    for (index, flags) in [
        &["--disable-slash-commands"][..],
        &["--settings", r#"{"disableBundledSkills":true}"#][..],
    ]
    .into_iter()
    .enumerate()
    {
        let log = workspace.path(&format!("disabled-debug-{index}.log"));
        let server = FakeAnthropic::answering(&["Received the text"]);
        let output = noa_code_command(Some(&server), None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CODE_DEBUG_LOGS_DIR", &log)
            .args(flags)
            .args(["-p", "--no-session-persistence", "/debug Example"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        assert!(!log.exists());
        assert!(
            !server.requests()[0]["messages"]
                .to_string()
                .contains("selected_skill")
        );
    }
}

#[test]
fn debug_log_path_and_categories_follow_the_cli_and_environment() {
    let workspace = Workspace::new();
    let config = workspace.path("mcp.json");
    let script = workspace.path("fixture.sh");
    std::fs::write(&script, MCP_STDIO_FIXTURE).unwrap();
    std::fs::write(
        &config,
        json!({"mcpServers":{
            "example":{"command":"sh","args":[script]},
            "broken":{"command":workspace.path("missing-mcp-executable-fixture")},
        }})
        .to_string(),
    )
    .unwrap();
    for (index, (switch, level, flags, expected)) in [
        ("express:*", "debug", &[][..], (false, false, false)),
        ("yes", "debug", &[][..], (true, true, true)),
        ("0", "debug", &["--debug=startup"][..], (true, false, false)),
        (
            "0",
            "debug",
            &["--debug", "startup"][..],
            (true, true, true),
        ),
        ("0", "debug", &["--debug=!startup"][..], (false, true, true)),
        (
            "0",
            "error",
            &["--debug=mcp,startup"][..],
            (false, false, true),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let log = workspace.path(&format!("env-{index}.log"));
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("DEBUG", switch)
            .env("CLAUDE_CODE_DEBUG_LOG_LEVEL", level)
            .env("CLAUDE_CODE_DEBUG_LOGS_DIR", &log)
            .args(flags)
            .args(["-p", "/mcp", "--mcp-config"])
            .arg(&config)
            .output()
            .unwrap();
        assert!(output.status.success(), "{flags:?}: {}", text(&output).1);
        if expected == (false, false, false) {
            assert!(!log.exists());
            continue;
        }
        let contents = std::fs::read_to_string(log).unwrap();
        assert_eq!(
            contents.contains("[DEBUG] [startup] Session configured"),
            expected.0,
            "{contents}"
        );
        assert_eq!(
            contents.contains("[DEBUG] [mcp] Startup connections: 1 connected out of 2 configured"),
            expected.1,
            "{contents}"
        );
        assert_eq!(
            contents.contains("[ERROR] [mcp] 1 server connection failures"),
            expected.2,
            "{contents}"
        );
        assert!(
            !contents.contains("missing-mcp-executable-fixture"),
            "{contents}"
        );
    }

    let env_log = workspace.path("overridden.log");
    let explicit = workspace.path("nested/explicit.log");
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CODE_DEBUG_LOGS_DIR", &env_log)
        .args(["-p", "/context", "--debug-file"])
        .arg(&explicit)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(!env_log.exists());
    assert!(
        std::fs::read_to_string(explicit)
            .unwrap()
            .contains("[DEBUG] [startup]")
    );
}
