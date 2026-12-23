use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

#[test]
fn sdk_mcp_stdio_shutdown_escalates_on_disable_and_exit() {
    let workspace = Workspace::new();
    let script = workspace.path("server.py");
    std::fs::write(
        &script,
        r#"
import json
import signal
import sys
import time

mode, path = sys.argv[1:]

def on_signal(number, frame):
    with open(path, "a") as log:
        print(number, time.monotonic_ns(), file=log)
    if (mode, number) in [("interrupt", signal.SIGINT), ("terminate", signal.SIGTERM)]:
        sys.exit(0)

signal.signal(signal.SIGINT, on_signal)
signal.signal(signal.SIGTERM, on_signal)
while True:
    line = sys.stdin.readline()
    if not line:
        signal.pause()
        continue
    request = json.loads(line)
    if request["method"] == "initialize":
        result = {"protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                  "serverInfo":{"name":mode,"version":"1"}}
    elif request["method"] == "tools/list":
        result = {"tools":[]}
    else:
        continue
    print(json.dumps({"jsonrpc":"2.0","id":request["id"],"result":result}), flush=True)
"#,
    )
    .unwrap();
    let servers = ["interrupt", "terminate", "kill"]
        .into_iter()
        .map(|name| {
            (
                name.to_owned(),
                json!({"command":"python3","args":[script, name, workspace.path(name)]}),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let config = json!({"mcpServers":servers}).to_string();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--strict-mcp-config", "--mcp-config", &config],
        &[("MCP_PROTOCOL_NEGOTIATION", "legacy")],
    );
    let status = stream.control("initial", json!({"subtype":"mcp_status"}));
    let servers = status["response"]["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 3);
    assert!(servers.iter().all(|server| server["status"] == "connected"));
    let reply = stream.control(
        "disable",
        json!({"subtype":"mcp_toggle","serverName":"interrupt","enabled":false}),
    );
    assert_eq!(reply["subtype"], "success", "{reply}");
    let interrupt = workspace.path("interrupt");
    let deadline = Instant::now() + Duration::from_secs(4);
    while std::fs::metadata(&interrupt).is_err() {
        assert!(Instant::now() < deadline, "server never received SIGINT");
        std::thread::sleep(Duration::from_millis(5));
    }
    let started = Instant::now();
    stream.finish();
    assert!(started.elapsed() >= Duration::from_millis(475));
    let events = |path| {
        std::fs::read_to_string(workspace.path(path))
            .unwrap()
            .lines()
            .map(|line| {
                let (signal, time) = line.split_once(' ').unwrap();
                (signal.parse::<u8>().unwrap(), time.parse::<u64>().unwrap())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        events("interrupt")
            .iter()
            .map(|event| event.0)
            .collect::<Vec<_>>(),
        [2]
    );
    for name in ["terminate", "kill"] {
        let events = events(name);
        assert_eq!(
            events.iter().map(|event| event.0).collect::<Vec<_>>(),
            [2, 15]
        );
        assert!(
            events[1].1 - events[0].1 >= 90_000_000,
            "{name}: {events:?}"
        );
    }
}

#[test]
fn print_mcp_loads_the_selected_inline_agents_servers_under_strict_config() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!("printf '%s\\n' \"$1\" >> started\n{MCP_STDIO_FIXTURE}"),
    )
    .unwrap();
    let stdio = |tag| json!({"command":"sh","args":[script,tag]});
    let definitions = json!({
        "reviewer":{"description":"Review","prompt":"Review.","mcpServers":[
            "shared",
            {"shared":stdio("replaced")},
            {"private":stdio("private")},
            {"restricted":stdio("restricted")}
        ]},
        "other":{"description":"Unselected","prompt":"Inspect.","mcpServers":[
            {"unselected":stdio("unselected")}
        ]}
    })
    .to_string();
    let shared = json!({"mcpServers":{"shared":stdio("shared")}}).to_string();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .current_dir(&workspace.0)
            .args([
                "-p",
                "/mcp",
                "--agents",
                &definitions,
                "--agent",
                "reviewer",
                "--mcp-config",
                &shared,
                "--settings",
                r#"{"deniedMcpServers":[{"serverName":"restricted"}]}"#,
            ])
            .args(args)
            .output()
            .unwrap()
    };
    for args in [["--strict-mcp-config"], ["--bare"]] {
        let output = run(&args);
        assert!(output.status.success(), "{}", text(&output).1);
        let report = text(&output).0;
        assert!(report.contains("mcp__shared__lookup"), "{report}");
        assert!(report.contains("mcp__private__lookup"), "{report}");
    }
    let mut started: Vec<_> = std::fs::read_to_string(workspace.path("started"))
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    started.sort();
    assert_eq!(started, ["private", "private", "shared", "shared"]);

    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &[
            "--agents",
            &definitions,
            "--agent",
            "reviewer",
            "--strict-mcp-config",
            "--allowedTools=mcp__private__lookup",
        ],
        &[("MCP_CONNECTION_NONBLOCKING", "0")],
    );
    let response = stream.control(
        "lookup",
        json!({"subtype":"mcp_call","tool":"mcp__private__lookup","arguments":{}}),
    );
    assert_eq!(response["subtype"], "success", "{response}");
    assert_eq!(
        response["response"]["content"][0]["text"],
        "fixture lookup result"
    );
    stream.finish();
}

#[test]
fn print_mcp_uses_the_configured_agents_exact_folder_trust() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    workspace.init_git();
    let folder = workspace.path("nested");
    std::fs::create_dir_all(folder.join(".claude/agents")).unwrap();
    let script = folder.join("server.sh");
    std::fs::write(&script, format!("touch started\n{MCP_STDIO_FIXTURE}")).unwrap();
    std::fs::write(
        folder.join(".claude/agents/reviewer.md"),
        format!(
            "---\nname: reviewer\ndescription: Review\nmcpServers:\n  - private:\n      command: sh\n      args: {}\n---\nReview.",
            json!([script])
        ),
    )
    .unwrap();
    let trust = |root: &Path| {
        std::fs::write(
            config.path(".claude.json"),
            json!({"projects":{root.to_str().unwrap():{"hasTrustDialogAccepted":true}}})
                .to_string(),
        )
        .unwrap();
    };
    let launch = |extra: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .current_dir(&folder)
            .args(["-p", "/mcp", "--settings", r#"{"agent":"reviewer"}"#])
            .args(extra)
            .output()
            .unwrap()
    };
    trust(&workspace.0);
    let denied = launch(&["--trust-project-instructions"]);
    assert!(denied.status.success(), "{}", text(&denied).1);
    assert!(text(&denied).1.contains("workspace has no saved trust"));
    assert!(!folder.join("started").exists());

    trust(&folder);
    let strict = launch(&["--strict-mcp-config"]);
    assert!(strict.status.success(), "{}", text(&strict).1);
    assert!(!folder.join("started").exists());
    let approved = launch(&[]);
    assert!(approved.status.success(), "{}", text(&approved).1);
    assert!(text(&approved).0.contains("mcp__private__lookup"));
    assert!(folder.join("started").exists());

    let path = folder.join("reviewer.jsonl");
    let journal = noa_code_agent::Session::create(
        &path,
        noa_code_agent::SessionConfig {
            cwd: folder.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            effort: "low".into(),
            permissions: "default".into(),
            compaction: true,
            system: "Saved agent prompt.".into(),
            agent: Some(noa_code_agent::SessionAgent {
                name: "reviewer".into(),
                tools: None,
                disallowed_tools: Vec::new(),
            }),
        },
    )
    .unwrap();
    drop(journal);
    let prior = std::fs::read(&path).unwrap();
    let resumed = launch(&["--resume", path.to_str().unwrap()]);
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    assert!(text(&resumed).0.contains("mcp__private__lookup"));
    assert_eq!(std::fs::read(&path).unwrap(), prior);

    std::fs::remove_file(folder.join("started")).unwrap();
    trust(&workspace.0);
    let revoked = launch(&["--resume", path.to_str().unwrap()]);
    assert!(revoked.status.success(), "{}", text(&revoked).1);
    assert!(!folder.join("started").exists());
    assert_eq!(std::fs::read(path).unwrap(), prior);
}
