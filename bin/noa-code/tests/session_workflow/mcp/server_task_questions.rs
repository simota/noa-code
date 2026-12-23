use super::support::MCP_SERVER_TASK_FIXTURE;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn terminal_mcp_task_questions_can_be_deferred_and_reopened_or_stopped() {
    for stop in [false, true] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(&script, MCP_SERVER_TASK_FIXTURE
            .replace(
                r#"            elif [ "$polls" -le 2 ]; then"#,
                r#"            elif [ ! -f updates.jsonl ]; then"#,
            )
            .replace(
                r#""workspace":{"method":"roots/list"}"#,
                r#""report":{"method":"elicitation/create","params":{"message":"Name the export","requestedSchema":{"type":"object","properties":{"title":{"type":"string","default":"Annual"}},"required":["title"]}}}"#,
            ))
            .unwrap();
        let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script,"completed"]}}})
            .to_string();
        let settings = json!({"hooks":{
            "Elicitation":[{"matcher":"fixture","hooks":[
                {"type":"command","command":"printf 'question\\n' >> questions; cat >/dev/null"}
            ]}],
            "ElicitationResult":[{"matcher":"fixture","hooks":[
                {"type":"command","command":"printf 'answer\\n' >> answers; cat >/dev/null"}
            ]}]
        }})
        .to_string();
        let server = FakeAnthropic::serving(vec![
            tool_batch([("export", "mcp__fixture__lookup", json!({}))]),
            reply("The export is in progress.", "end_turn"),
            reply("The export task ended.", "end_turn"),
        ]);
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm")
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("MCP_PROTOCOL_NEGOTIATION", "auto")
            .env("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "120000");
        let mut steps = vec![
            ("Enter send", "Export a report.\r"),
            ("Enter a field number or send, decline, cancel:", "1\r"),
            ("Enter a value (or :omit):", "Quarterly\r"),
            (r#"title = "Quarterly""#, "\x1b"),
            ("MCP question deferred.", ""),
            ("Enter send", "/tasks\r"),
            ("awaiting input", if stop { "x" } else { "\r" }),
        ];
        if !stop {
            steps.extend([
                ("Answer pending question", "\r"),
                (r#"title = "Quarterly""#, ""),
                ("Enter reply", "send\r"),
            ]);
        }
        steps.extend([("The export task ended.", ""), ("Enter send", "/exit\r")]);
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--trust-project-instructions",
                "--strict-mcp-config",
                "--mcp-config",
                &config,
                "--settings",
                &settings,
                "--allowedTools=mcp__fixture__lookup",
            ],
            &steps,
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        assert_eq!(
            std::fs::read_to_string(workspace.path("questions")).unwrap(),
            "question\n"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path("answers")).unwrap_or_default(),
            if stop { "" } else { "answer\n" },
        );
        let updates = std::fs::read_to_string(workspace.path("updates.jsonl")).unwrap_or_default();
        let cancellations =
            std::fs::read_to_string(workspace.path("cancels.jsonl")).unwrap_or_default();
        if stop {
            assert!(updates.is_empty(), "{updates}");
            let rpc: Value = serde_json::from_str(&cancellations).unwrap();
            assert_eq!(rpc["params"]["taskId"], "report-42");
        } else {
            let rpc: Value = serde_json::from_str(&updates).unwrap();
            assert_eq!(
                rpc["params"]["inputResponses"]["report"],
                json!({"action":"accept","content":{"title":"Quarterly"}})
            );
            assert!(cancellations.is_empty(), "{cancellations}");
        }
    }
}

#[test]
fn terminal_mcp_task_questions_follow_server_status_while_deferred() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        MCP_SERVER_TASK_FIXTURE.replace(
            r#"            elif [ "$polls" -le 2 ]; then
                result='{"resultType":"complete","taskId":"report-42","status":"input_required","pollIntervalMs":250,"inputRequests":{"workspace":{"method":"roots/list"}}}'"#,
            r#"            elif [ ! -f replace-question ] || [ "$polls" -lt 3 ]; then
                result='{"resultType":"complete","taskId":"report-42","status":"input_required","pollIntervalMs":250,"inputRequests":{"name":{"method":"elicitation/create","params":{"message":"Name the export","requestedSchema":{"type":"object"}}}}}'
            elif [ ! -f finish-export ]; then
                result='{"resultType":"complete","taskId":"report-42","status":"input_required","pollIntervalMs":250,"inputRequests":{"review":{"method":"elicitation/create","params":{"message":"Review the export","requestedSchema":{"type":"object"}}}}}'"#,
        ),
    )
    .unwrap();
    let config =
        json!({"mcpServers":{"fixture":{"command":"sh","args":[script,"completed"]}}}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("export", "mcp__fixture__lookup", json!({}))]),
        reply("The export is in progress.", "end_turn"),
        reply("The export completed on the server.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm")
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("MCP_PROTOCOL_NEGOTIATION", "auto")
        .env("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "120000");
    let mut steps = VecDeque::from([
        ("Enter send", "Export a report.\r", None),
        ("Enter reply", "\x1b", None),
        (
            "MCP question deferred.",
            "",
            Some(workspace.path("replace-question")),
        ),
        ("Enter reply", "\x1b", None),
        (
            "MCP question deferred.",
            "",
            Some(workspace.path("finish-export")),
        ),
        ("The export completed on the server.", "", None),
        ("Enter send", "/exit\r", None),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__fixture__lookup",
        ],
        true,
        move |text| {
            let end = terminal_prompt(text, steps.front()?.0)?;
            let (_, input, release) = steps.pop_front().unwrap();
            if let Some(release) = release {
                std::fs::write(release, "").unwrap();
            }
            Some((end, input.into()))
        },
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert_eq!(screen.matches("Name the export").count(), 1, "{screen}");
    assert_eq!(screen.matches("Review the export").count(), 1, "{screen}");
    assert!(!workspace.path("updates.jsonl").exists());
    assert!(!workspace.path("cancels.jsonl").exists());
    let calls = std::fs::read_to_string(workspace.path("initial.jsonl")).unwrap();
    assert_eq!(calls.lines().count(), 1, "{calls}");
    let messages = server.requests()[2]["messages"].to_string();
    assert!(messages.contains("Export complete"), "{messages}");
}

#[test]
fn terminal_can_wait_for_mcp_server_tasks_and_one_shot_omits_task_capability() {
    for interactive in [true, false] {
        let workspace = Workspace::new();
        let script = workspace.path("server.sh");
        std::fs::write(&script, MCP_SERVER_TASK_FIXTURE).unwrap();
        let config = json!({"mcpServers":{"fixture":{"command":"sh","args":[script,"completed"]}}})
            .to_string();
        let server = FakeAnthropic::serving(vec![
            tool_batch([("lookup", "mcp__fixture__lookup", json!({}))]),
            reply("The final response.", "end_turn"),
        ]);
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm")
            .env("ENABLE_TOOL_SEARCH", "false")
            .env("MCP_PROTOCOL_NEGOTIATION", "auto")
            .env("CLAUDE_AUTO_BACKGROUND_TASKS", "1");
        let options = [
            "--trust-project-instructions",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__fixture__lookup",
        ];
        let output = if interactive {
            command.env("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "0");
            terminal_sequence_with_stdout(
                command,
                &options,
                &[
                    ("Enter send", "Export a report.\r"),
                    ("Enter send", "/exit\r"),
                ],
                true,
            )
        } else {
            command
                .args(options)
                .args(["--no-session-persistence", "-p", "Export a report."])
                .output()
                .unwrap()
        };
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stdout}\n{stderr}");
        let initial: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("initial.jsonl")).unwrap())
                .unwrap();
        let extensions =
            &initial["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"]["extensions"];
        let messages = server.requests()[1]["messages"].to_string();
        if interactive {
            assert_eq!(*extensions, json!({"io.modelcontextprotocol/tasks":{}}));
            assert!(messages.contains("Export complete"), "{messages}");
            assert!(!messages.contains("Background task ID"), "{messages}");
        } else {
            assert!(extensions.is_null());
            assert!(!workspace.path("polls.jsonl").exists());
            assert!(
                messages.contains("Unsupported result type 'task'"),
                "{messages}"
            );
        }
    }
}
