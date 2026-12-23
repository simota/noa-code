use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn sdk_async_hook_context_is_delivered_on_the_next_prompt() {
    let workspace = Workspace::new();
    std::fs::write(workspace.path("fixture.txt"), "fixture").unwrap();
    let settings = json!({"hooks":{
        "UserPromptSubmit":[{"hooks":[{
            "type":"command", "async":true,
            "command":concat!(
                "case \"$(cat)\" in *'inspect the fixture'*) ",
                "while [ ! -f release-hook ]; do sleep .02; done; ",
                "printf 'hook log\\n%s%s%s%s\\nmore log\\n' '{\"continue\":false,\"decision\":\"block\",' ",
                "'\"systemMessage\":\"fixture async system message\",' ",
                "'\"hookSpecificOutput\":{\"hookEventName\":\"UserPromptSubmit\",' ",
                "'\"additionalContext\":\"fixture async additional context\"}}'; ",
                "touch hook-replied; exit 1;; esac"
            ),
        }]}],
        "PostToolUse":[{"matcher":"Read","hooks":[{
            "type":"command",
            "command":"touch release-hook; while [ ! -f hook-replied ]; do sleep .02; done; sleep .1",
            "timeout":5,
        }]}]
    }});
    let answers = vec![
        tool_batch([("read-1", "read", json!({"path":"fixture.txt"}))]),
        reply("Initial response.", "end_turn"),
        reply("Follow-up response.", "end_turn"),
    ];
    let server = FakeAnthropic::serving(answers);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--settings",
            &settings.to_string(),
            "--model",
            "claude-sonnet-5-5",
        ],
    );
    let mut turn = |prompt, answer| {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        loop {
            let event = stream.event();
            assert!(!event.to_string().contains("fixture async "), "{event}");
            if event["type"] == "result" {
                assert_eq!(event["is_error"], false, "{event}");
                assert_eq!(event["result"], answer);
                break;
            }
        }
    };
    turn("Please inspect the fixture.", "Initial response.");
    assert!(workspace.path("hook-replied").exists());
    assert_eq!(server.requests().len(), 2);
    turn("Now continue.", "Follow-up response.");
    stream.finish();
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    for request in &requests[..2] {
        assert!(!request["messages"].to_string().contains("fixture async "));
    }
    let messages = requests[2]["messages"].to_string();
    assert_eq!(messages.matches("fixture async system message").count(), 1);
    assert_eq!(
        messages.matches("fixture async additional context").count(),
        1
    );
    assert!(!messages.contains("hook log"));
}

#[test]
fn sdk_async_session_start_deduplicates_a_resumed_session() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{
        "SessionStart":[{"hooks":[{
            "type":"command",
            "async":true,
            "command":"cat start-output.json; touch start-output-ready",
        },{
            "type":"command",
            "command":"if [ -f synchronous-start ]; then printf 'synchronous start context'; fi",
        }]}],
        "UserPromptSubmit":[{"hooks":[{
            "type":"command",
            "command":"while [ ! -f start-output-ready ]; do sleep .02; done; sleep .1",
            "timeout":5,
        }]}],
    }})
    .to_string();
    let mut answers = ["First.", "Resumed.", "Updated.", "Reset."].into_iter();
    let server = FakeAnthropic::serving_requests(
        8,
        move |request| {
            if request.get("max_tokens").is_some() {
                reply(answers.next().unwrap(), "end_turn")
            } else {
                let body = r#"{"input_tokens":7}"#;
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
            }
        },
        || {},
    );
    let mut session_id = None;
    for (prompt, answer, label) in [
        ("Start a conversation.", "First.", "initial"),
        ("Resume the conversation.", "Resumed.", "initial"),
        ("Resume after an update.", "Updated.", "updated"),
        ("Resume with synchronous context.", "Reset.", "updated"),
    ] {
        let _ = std::fs::remove_file(workspace.path("start-output-ready"));
        if answer == "Reset." {
            std::fs::write(workspace.path("synchronous-start"), "").unwrap();
        }
        std::fs::write(
            workspace.path("start-output.json"),
            json!({
                "systemMessage":format!("async start system {label}"),
                "hookSpecificOutput":{
                    "hookEventName":"SessionStart",
                    "additionalContext":format!("async start context {label}"),
                }
            })
            .to_string(),
        )
        .unwrap();
        let mut flags = vec!["--settings", &settings, "--model", "claude-sonnet-5-5"];
        if let Some(id) = session_id.as_deref() {
            flags.extend(["--resume", id]);
        }
        let mut stream = PrintStream::start_with(&workspace, &server, &flags);
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        let result = stream.until("result");
        assert_eq!(result["is_error"], false, "{result}");
        assert_eq!(result["result"], answer);
        session_id = Some(result["session_id"].as_str().unwrap().to_owned());
        stream.finish();
        assert!(workspace.path("start-output-ready").is_file());
    }
    let requests: Vec<_> = server
        .requests()
        .into_iter()
        .filter(|request| request.get("max_tokens").is_some())
        .collect();
    assert_eq!(requests.len(), 4, "{requests:?}");
    for (index, request) in requests.iter().enumerate() {
        let messages = request["messages"].to_string();
        for field in ["system", "context"] {
            assert_eq!(
                messages
                    .matches(&format!("async start {field} initial"))
                    .count(),
                1,
                "{messages}"
            );
            assert_eq!(
                messages
                    .matches(&format!("async start {field} updated"))
                    .count(),
                index.saturating_sub(1),
                "{messages}"
            );
        }
        assert_eq!(messages.contains("synchronous start context"), index == 3);
    }
}

#[test]
fn sdk_async_rewake_hook_wakes_an_idle_session_without_a_second_prompt() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command",
        "async":true,
        "asyncRewake":true,
        "timeout":8,
        "command":concat!(
            "while [ ! -f release-hook ]; do sleep 0.02; done; ",
            "printf 'stdout must not win'; printf 'rewake <fixture>' >&2; exit 2"
        ),
    }]}]}});
    let server = FakeAnthropic::answering(&["Initial response.", "Woke for the hook."]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--settings",
            &settings.to_string(),
            "--model",
            "claude-sonnet-5-5",
        ],
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Run the first turn."}}));
    let initial = stream.until("result");
    assert_eq!(initial["is_error"], false, "{initial}");
    assert_eq!(initial["result"], "Initial response.");
    assert_eq!(server.requests().len(), 1);
    std::fs::write(workspace.path("release-hook"), "").unwrap();
    let rewoke = stream.until("result");
    assert_eq!(rewoke["is_error"], false, "{rewoke}");
    assert_eq!(rewoke["result"], "Woke for the hook.");
    stream.finish();
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let messages = requests[1]["messages"].to_string();
    assert!(messages.contains("<system-reminder>"), "{messages}");
    assert!(
        messages.contains("UserPromptSubmit hook exited with code 2"),
        "{messages}"
    );
    assert!(messages.contains("rewake &lt;fixture&gt;"), "{messages}");
    assert!(!messages.contains("stdout must not win"), "{messages}");
}

#[test]
fn interactive_async_rewake_session_start_can_wake_before_the_first_prompt() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&["Woke from startup."]);
    let mut process = noa_code_command(Some(&server), None);
    process
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0);
    let settings = json!({"hooks":{"SessionStart":[{"matcher":"startup","hooks":[{
        "type":"command",
        "asyncRewake":true,
        "timeout":8,
        "command":"sleep 0.1; printf 'startup reminder'; exit 2",
    }]}]}});
    let output = terminal_sequence_with_stdout(
        process,
        &[
            "--trust-project-instructions",
            "--settings",
            &settings.to_string(),
            "--model",
            "claude-sonnet-5-5",
        ],
        &[("Woke from startup.", ""), ("Enter send", "/exit\r")],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let messages = requests[0]["messages"].to_string();
    assert!(
        messages.contains("SessionStart hook exited with code 2"),
        "{messages}"
    );
    assert!(messages.contains("startup reminder"), "{messages}");
}
