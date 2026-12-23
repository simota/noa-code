use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::terminal::drive_terminal_with_input;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_workspace_permission_grants_distinguish_project_trust_and_personal_local_files() {
    let outside = Workspace::new();
    let file = outside.path("fixture.txt");
    std::fs::write(&file, "workspace directory fixture").unwrap();
    let workspace = Workspace::new();
    workspace.init_git();
    let settings = json!({"permissions":{
        "allow":["Bash(printf project-grant)"],
        "additionalDirectories":[outside.0],
        "deny":[format!("Read(/{})",outside.path("blocked.txt").display())]
    }});
    std::fs::write(outside.path("blocked.txt"), "deny fixture").unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::create_dir(workspace.path("config")).unwrap();
    let settings_file = workspace.path(".claude/settings.json");
    std::fs::write(&settings_file, settings.to_string()).unwrap();
    let local = workspace.path(".claude/settings.local.json");
    std::fs::write(&local, settings.to_string()).unwrap();
    let trust = workspace.path("config/.claude.json");

    for (source, saved, tracked, admitted) in [
        ("project", false, false, false),
        ("project", true, false, true),
        ("local", false, false, true),
        ("local", false, true, false),
        ("local", true, true, true),
    ] {
        if tracked {
            workspace.git(&["add", "-f", ".claude/settings.local.json"]);
        }
        std::fs::write(
            &trust,
            json!({"projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":saved}}})
                .to_string(),
        )
        .unwrap();
        let mut stream = PrintStream::offline(
            &workspace,
            &["--no-session-persistence", "--setting-sources", source],
        );
        let read = stream.control("read", json!({"subtype":"read_file","path":file}));
        assert_eq!(
            read["subtype"] == "success",
            admitted,
            "{source} {saved} {tracked}: {read}"
        );
        assert_eq!(
            stream.control(
                "blocked",
                json!({"subtype":"read_file","path":outside.path("blocked.txt")})
            )["subtype"],
            "error"
        );
        stream.finish();
    }
}

#[test]
fn inherited_workspace_trust_prompts_for_the_session_directories_permission_grants() {
    let workspace = Workspace::new();
    let cwd = workspace.path("nested");
    let config = workspace.path("config");
    std::fs::create_dir_all(cwd.join(".claude")).unwrap();
    std::fs::create_dir(&config).unwrap();
    let outside = workspace.path("additional");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(
        cwd.join(".claude/settings.json"),
        json!({"permissions":{"allow":["Bash(printf workspace-grant)"],"additionalDirectories":[outside]}}).to_string()
    ).unwrap();
    let trust = config.join(".claude.json");
    std::fs::write(
        &trust,
        json!({
            "projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":true}}
        })
        .to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&cwd)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint");
    let output = drive_terminal_with_input(command, &["repl", "--plain"], false, |screen| {
        terminal_prompt(screen, "Trust this workspace? [y/N] ")
            .map(|end| (end, "y\n".into()))
            .or_else(|| terminal_prompt(screen, "noa-code> ").map(|end| (end, "/exit\n".into())))
    });
    assert!(output.status.success(), "{:?}", text(&output));
    let screen = text(&output).1;
    assert!(
        screen.contains("Allow \"Bash(printf workspace-grant)\""),
        "{screen}"
    );
    assert!(
        screen.contains(&format!("Directory {outside:?}")),
        "{screen}"
    );
    let persisted: Value = serde_json::from_slice(&std::fs::read(trust).unwrap()).unwrap();
    assert_eq!(
        persisted["projects"][cwd.to_str().unwrap()]["hasTrustDialogAccepted"],
        true
    );
}

#[test]
fn sdk_read_file_returns_bounded_bytes_and_requires_a_working_directory_grant() {
    let workspace = Workspace::new();
    let primary = workspace.path("primary");
    let extra = workspace.path("extra");
    for root in [&primary, &extra] {
        std::fs::create_dir(root).unwrap();
    }
    let extra_alias = workspace.path("extra-alias");
    std::os::unix::fs::symlink(&extra, &extra_alias).unwrap();
    for (name, contents) in [
        ("text", "A😀B\r\nC".as_bytes()),
        ("invalid", &[0xff, 0x80][..]),
        ("ask", b"approval needed"),
        ("denied", b"blocked by settings"),
        ("blank", b""),
    ] {
        std::fs::write(primary.join(name), contents).unwrap();
    }
    std::fs::write(extra.join("file"), b"additional directory").unwrap();
    std::fs::write(workspace.path("outside"), b"outside scope").unwrap();
    for (link, target) in [
        ("alias", "text"),
        ("blocked_alias", "text"),
        ("nested_alias", "blocked_alias"),
        ("denied_alias", "denied"),
        ("additional_alias", "../extra/file"),
        ("escape", "../outside"),
    ] {
        std::os::unix::fs::symlink(target, primary.join(link)).unwrap();
    }
    let frames = [
        ("text", json!({"path":"missing/../text/"})),
        ("partial", json!({"path":"text","max_bytes":3})),
        (
            "base64",
            json!({"path":"text","max_bytes":3,"encoding":"base64"}),
        ),
        ("invalid", json!({"path":"invalid"})),
        ("blank", json!({"path":"blank","encoding":"base64"})),
        ("alias", json!({"path":"alias"})),
        ("additional", json!({"path":"../extra/file"})),
        ("launch-alias", json!({"path":"../extra-alias/file"})),
        ("additional-alias", json!({"path":"additional_alias"})),
        ("ask", json!({"path":"ask"})),
        ("denied", json!({"path":"denied_alias"})),
        ("nested", json!({"path":"nested_alias"})),
        ("missing", json!({"path":"missing"})),
        ("outside", json!({"path":"../outside"})),
        ("escape", json!({"path":"escape"})),
        ("directory", json!({"path":"."})),
        ("malformed", json!({"path":23})),
        ("control", json!({"path":"no\u{001b}file"})),
    ]
    .into_iter()
    .map(|(id, mut request)| {
        request["subtype"] = json!("read_file");
        format!(
            "{}\n",
            json!({"type":"control_request","request_id":id,"request":request})
        )
    })
    .collect::<String>();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            primary.to_str().unwrap(),
            "--add-dir",
            extra_alias.to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"ask":["Read(./ask)"],"deny":["Read(./denied)","Read(./blocked_alias)"]}}"#,
            "--allowedTools",
            "Read",
            "--tools",
            "",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
        ],
        &frames,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let responses = text(&output)
        .0
        .lines()
        .map(|line| {
            let frame: Value = serde_json::from_str(line).unwrap();
            assert_eq!(frame["type"], "control_response");
            let response = frame["response"].clone();
            (
                response["request_id"].as_str().unwrap().to_owned(),
                response,
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let file = |name: &str| &responses[name]["response"];
    let primary = primary.canonicalize().unwrap();
    assert_eq!(
        *file("text"),
        json!({"contents":"A😀B\r\nC","lossy":false,"absPath":primary.join("text"),"requested_path":"missing/../text/"})
    );
    assert_eq!(file("partial")["contents"], "A�");
    assert_eq!(file("partial")["lossy"], true);
    assert_eq!(file("partial")["truncated"], true);
    assert_eq!(file("base64")["contents"], "QfCf");
    assert_eq!(file("base64")["encoding"], "base64");
    assert!(file("base64").get("lossy").is_none());
    assert_eq!(file("invalid")["contents"], "��");
    assert_eq!(file("invalid")["lossy"], true);
    assert_eq!(file("blank")["contents"], "");
    assert!(file("blank").get("truncated").is_none());
    assert_eq!(file("alias")["absPath"], json!(primary.join("alias")));
    assert_eq!(file("additional")["contents"], "additional directory");
    assert_eq!(file("launch-alias")["contents"], "additional directory");
    assert_eq!(
        file("launch-alias")["absPath"],
        json!(primary.parent().unwrap().join("extra-alias/file"))
    );
    assert_eq!(file("additional-alias")["contents"], "additional directory");
    for (id, path) in [
        ("ask", "ask"),
        ("denied", "denied_alias"),
        ("nested", "nested_alias"),
        ("missing", "missing"),
        ("outside", "../outside"),
        ("escape", "escape"),
        ("directory", "."),
        ("malformed", ""),
        ("control", "nofile"),
    ] {
        assert_eq!(responses[id]["subtype"], "error");
        assert_eq!(responses[id]["error"], format!("read denied: {path}"));
    }
}

#[test]
fn sdk_context_usage_reads_saved_messages_and_latest_usage_without_a_model_call() {
    use noa_code_agent::{MessageLog, Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason, TokenUsage};

    let workspace = Workspace::new();
    let path = workspace.path("context.jsonl");
    let mut log = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Fixture launch instructions.".into(),
            agent: None,
        },
    )
    .unwrap();
    log.append(
        &Message {
            role: Role::User,
            blocks: vec![Block::Text("Count this user prompt.".into())],
        },
        None,
    )
    .unwrap();
    log.record_model_reply(
        &Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Count this response too.".into())],
        },
        &StopReason::EndTurn,
        TokenUsage {
            input_tokens: Some(100),
            output_tokens: Some(20),
            cache_read_input_tokens: Some(40),
            cache_write_input_tokens: Some(15),
            ..TokenUsage::default()
        },
        None,
    )
    .unwrap();
    drop(log);
    let original = std::fs::read(&path).unwrap();
    let frames = [
        json!({"subtype":"get_context_usage","detail":"summary"}),
        json!({"subtype":"get_context_usage","detail":"unsupported"}),
        json!({"subtype":"get_context_usage","detail":null}),
    ]
    .into_iter()
    .enumerate()
    .map(|(id, request)| {
        format!(
            "{}\n",
            json!({"type":"control_request","request_id":id.to_string(),"request":request})
        )
    })
    .collect::<String>();
    let output = noa_code(
        None,
        &[
            "-p",
            "--resume",
            path.to_str().unwrap(),
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--tools",
            "Read",
            "--disable-slash-commands",
        ],
        &frames,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let responses = text(&output)
        .0
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 3);
    assert!(
        responses
            .iter()
            .all(|frame| frame["type"] == "control_response")
    );
    let summary = &responses[0]["response"]["response"];
    assert_eq!(summary["model"], "claude-sonnet-5-5");
    assert_eq!(summary["totalTokens"], 175);
    assert_eq!(summary["apiUsage"]["cache_creation_input_tokens"], 15);
    assert_eq!(summary["isAutoCompactEnabled"], false);
    assert!(summary.get("autoCompactThreshold").is_none());
    assert!(
        summary["categories"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "system_tools" && row["tokens"].as_u64().unwrap() > 0)
    );
    assert_eq!(summary["messageBreakdown"]["userMessageTokens"], 6);
    assert_eq!(summary["messageBreakdown"]["assistantMessageTokens"], 6);
    assert_eq!(summary["gridRows"].as_array().unwrap().len(), 10);
    assert_eq!(summary["gridRows"][0].as_array().unwrap().len(), 20);
    assert_eq!(
        responses[1]["response"]["error"],
        "get_context_usage: detail must be 'summary' or 'full'"
    );
    assert_eq!(&responses[2]["response"]["response"], summary);
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn sdk_full_context_counts_through_the_provider_with_no_generation_request() {
    let body = r#"{"input_tokens":7}"#;
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = FakeAnthropic::serving(vec![response; 2]);
    let workspace = Workspace::new();
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--system-prompt",
            "Fixture system",
            "--tools",
            "",
            "--no-session-persistence",
        ],
        concat!(
            r#"{"type":"control_request","request_id":"summary","request":{"subtype":"get_context_usage","detail":"summary"}}"#,
            "\n",
            r#"{"type":"control_request","request_id":"full","request":{"subtype":"get_context_usage"}}"#,
            "\n",
        ),
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let responses = text(&output)
        .0
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(responses.len(), 2);
    assert_eq!(responses[0]["response"]["request_id"], "summary");
    assert_eq!(responses[1]["response"]["request_id"], "full");
    assert!(
        responses[0]["response"]["response"]["totalTokens"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(responses[1]["response"]["response"]["totalTokens"], 0);
    assert!(responses[1]["response"]["response"]["apiUsage"].is_null());
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|request| request.get("stream").is_none() && request.get("max_tokens").is_none())
    );
    assert!(
        requests
            .iter()
            .any(|request| request["system"] == "Fixture system")
    );
    assert!(requests.iter().any(|request| request["system"] == ""));
}
