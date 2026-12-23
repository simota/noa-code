use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::mcp_fixtures::mcp_stdio_initialized_command;
use crate::support::mcp_fixtures::mcp_stdio_request;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[test]
fn ide_command_reports_workspace_candidates_without_starting_a_model_turn() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let ide = config.path("ide");
    let bin = config.path("bin");
    std::fs::create_dir(&bin).unwrap();
    noa_code_tools::subprocess::write_executable(
        bin.join("code"),
        "#!/bin/sh\n: > attempted-install\n",
    )
    .unwrap();
    std::fs::create_dir(&ide).unwrap();
    std::fs::set_permissions(&ide, std::fs::Permissions::from_mode(0o700)).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("PATH", &bin)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", config.path("state"))
            .args([
                "-p",
                "--no-session-persistence",
                "--verbose",
                "--output-format",
                "stream-json",
            ]);
        command
    };
    let run = |flags: &[&str]| {
        let output = command().args(flags).arg("/ide").output().unwrap();
        assert!(output.status.success(), "{flags:?}: {:?}", text(&output));
        let events: Vec<Value> = text(&output)
            .0
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let result = events.last().unwrap();
        assert_eq!(result["type"], "result");
        assert_eq!(result["num_turns"], 0);
        result["result"].as_str().unwrap().to_owned()
    };
    assert_eq!(run(&["--ide"]), "No available IDEs detected.");
    assert!(!workspace.path("attempted-install").exists());
    for (port, name) in [(20003, "Editor A"), (20004, "Editor B")] {
        let lock = ide.join(format!("{port}.lock"));
        std::fs::write(
            &lock,
            json!({
                "workspaceFolders":[workspace.0],"transport":"ws",
                "ideName":name,"authToken":"synthetic-ide-token"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::set_permissions(lock, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let report = run(&[]);
    assert!(report.contains("Editor A") && report.contains("Editor B"));
    assert!(!report.contains("synthetic-ide-token"));
    assert_eq!(
        run(&["--safe-mode"]),
        "IDE integration is unavailable with the active settings."
    );
    assert_eq!(
        run(&[
            "--settings",
            r#"{"deniedMcpServers":[{"serverName":"ide"}]}"#
        ]),
        "No available IDEs detected.",
    );
}

#[test]
fn print_mcp_reports_the_stdio_server_and_its_tools_without_a_model() {
    let workspace = Workspace::new();
    let config = workspace.path("mcp.json");
    let script = workspace.path("fixture.sh");
    std::fs::write(&script, MCP_STDIO_FIXTURE).unwrap();
    std::fs::write(
        &config,
        json!({"mcpServers":{"example":{"command":"sh","args":[script]}}}).to_string(),
    )
    .unwrap();
    let output = noa_code(
        None,
        &[
            "-p",
            "--output-format",
            "json",
            "/mcp",
            "--mcp-config",
            config.to_str().unwrap(),
            "--strict-mcp-config",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["local_command"], "mcp");
    assert_eq!(result["num_turns"], 0);
    let report = result["result"].as_str().unwrap();
    assert!(report.contains("example"));
    assert!(report.contains("mcp__example__lookup"));
}

#[test]
fn mcp_registration_round_trips_in_the_local_scope() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(&script, MCP_STDIO_FIXTURE).unwrap();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(&workspace.0)
            .args(args)
            .output()
            .unwrap()
    };
    let added = run(&[
        "mcp",
        "add",
        "example",
        "--",
        "sh",
        script.to_str().unwrap(),
    ]);
    assert!(added.status.success(), "{}", text(&added).1);
    let get = run(&["mcp", "get", "example"]);
    assert!(get.status.success(), "{}", text(&get).1);
    assert!(text(&get).0.contains("mcp__example__lookup"));
    let removed = run(&["mcp", "remove", "example"]);
    assert!(removed.status.success(), "{}", text(&removed).1);
    let list = run(&["mcp", "list"]);
    assert!(list.status.success(), "{}", text(&list).1);
    assert_eq!(text(&list).0.trim(), "No MCP servers configured.");
}

#[test]
fn mcp_stdio_receives_the_launch_directory_and_honors_an_explicit_override() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let nested = workspace.path("nested");
    std::fs::create_dir(&nested).unwrap();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!(
            "printf '%s\\n' \"$PWD\" \"$CLAUDE_PROJECT_DIR\" \"$1\" > launch-context\n{MCP_STDIO_FIXTURE}"
        ),
    )
    .unwrap();
    std::fs::write(
        config.path("settings.json"),
        r#"{"enabledMcpjsonServers":["project"]}"#,
    )
    .unwrap();
    let run = |cwd: &Path, inherited: Option<&str>, args: &[&str]| {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(cwd)
            .args(args);
        match inherited {
            Some(value) => command.env("CLAUDE_PROJECT_DIR", value),
            None => command.env_remove("CLAUDE_PROJECT_DIR"),
        };
        command.output().unwrap()
    };
    let directory = nested.canonicalize().unwrap();
    for (name, scope, inherited, configured, argument) in [
        ("user", "user", None, None, "expansion-default"),
        ("local", "local", Some("inherited"), None, "inherited"),
        ("project", "project", Some("inherited"), None, "inherited"),
        (
            "override",
            "user",
            Some("inherited"),
            Some("configured"),
            "inherited",
        ),
    ] {
        let mut definition = json!({
            "command":"sh", "args":[script,"${CLAUDE_PROJECT_DIR:-expansion-default}"]
        });
        if let Some(value) = configured {
            definition["env"] = json!({"CLAUDE_PROJECT_DIR":value});
        }
        let added = run(
            &workspace.0,
            inherited,
            &[
                "mcp",
                "add-json",
                "--scope",
                scope,
                name,
                &definition.to_string(),
            ],
        );
        assert!(added.status.success(), "{:?}", text(&added));
        let get = run(&nested, inherited, &["mcp", "get", name]);
        assert!(get.status.success(), "{:?}", text(&get));
        assert!(
            text(&get).0.contains(&format!("mcp__{name}__lookup")),
            "{:?}",
            text(&get)
        );
        let captured = std::fs::read_to_string(nested.join("launch-context")).unwrap();
        let expected = configured.unwrap_or_else(|| directory.to_str().unwrap());
        assert_eq!(
            captured,
            format!("{}\n{expected}\n{argument}\n", directory.display())
        );
    }
}

#[test]
fn mcp_stdio_sets_the_host_marker_without_inheriting_the_child_session_marker() {
    let workspace = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!(
            "printf '%s:%s\\n' \"$CLAUDECODE\" \"${{CLAUDE_CODE_CHILD_SESSION-unset}}\" > markers\n{MCP_STDIO_FIXTURE}"
        ),
    )
    .unwrap();
    let run = |args: &[&str], inherited: bool| {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .current_dir(&workspace.0)
            .args(args);
        if inherited {
            command
                .env("CLAUDECODE", "inherited")
                .env("CLAUDE_CODE_CHILD_SESSION", "1");
        } else {
            command
                .env_remove("CLAUDECODE")
                .env_remove("CLAUDE_CODE_CHILD_SESSION");
        }
        let output = command.output().unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
    };
    let mut config = json!({"type":"stdio","command":"sh","args":[script]});
    run(
        &["mcp", "add-json", "default-markers", &config.to_string()],
        false,
    );
    config["env"] = json!({"CLAUDECODE":"configured","CLAUDE_CODE_CHILD_SESSION":"explicit"});
    run(
        &["mcp", "add-json", "explicit-markers", &config.to_string()],
        false,
    );
    for (name, inherited, expected) in [
        ("default-markers", false, "1:unset\n"),
        ("default-markers", true, "1:unset\n"),
        ("explicit-markers", true, "configured:explicit\n"),
    ] {
        run(&["mcp", "get", name], inherited);
        assert_eq!(
            std::fs::read_to_string(workspace.path("markers")).unwrap(),
            expected,
            "{name}, inherited={inherited}"
        );
    }
}

#[test]
fn mcp_serve_exposes_workspace_tools_and_enforces_permissions() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({"permissions":{
            "deny":["Read(./blocked.txt)","Write(./blocked.txt)"],
            "ask":["Read(./review.txt)"]
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(workspace.path("blocked.txt"), "blocked fixture").unwrap();
    std::fs::write(workspace.path("review.txt"), "approval fixture").unwrap();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2026-07-28", &[], None);
    let list = mcp_stdio_request(&mut stream, json!(2), "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let schema =
        |name: &str| &tools.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"];
    assert_eq!(
        schema("Edit")["required"],
        json!(["file_path", "old_string", "new_string"])
    );
    assert!(!tools.iter().any(|tool| tool["name"] == "Bash"), "{list}");
    assert_eq!(
        schema("NotebookEdit")["required"],
        json!(["notebook_path", "new_source"])
    );

    let mut next = 3;
    let mut call = |name: &str, arguments: Value| {
        let response = mcp_stdio_request(
            &mut stream,
            json!(next),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        next += 1;
        response
    };
    let result = call(
        "Write",
        json!({"file_path":"note.txt","content":"Before\n"}),
    );
    assert!(result["result"]["isError"].is_null(), "{result}");
    let text = |response: &Value| {
        serde_json::from_str::<Value>(response["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let response = text(&call("Read", json!({"file_path":"note.txt"})));
    assert_eq!(response["file"]["content"], "Before");
    assert_eq!(response["file"]["startLine"], 1);
    let result = call(
        "Edit",
        json!({"file_path":"note.txt","old_string":"Before","new_string":"After"}),
    );
    assert!(result["result"]["isError"].is_null(), "{result}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("note.txt")).unwrap(),
        "After\n"
    );
    let notebook = workspace.path("demo.ipynb");
    std::fs::write(
        &notebook,
        json!({"nbformat":4,"nbformat_minor":5,"metadata":{},"cells":[]}).to_string(),
    )
    .unwrap();
    let result = call("Read", json!({"file_path":"demo.ipynb"}));
    assert!(result["result"]["isError"].is_null(), "{result}");
    let result = call(
        "NotebookEdit",
        json!({
            "notebook_path":"demo.ipynb","new_source":"print(42)","cell_type":"code","edit_mode":"insert",
        }),
    );
    assert!(result["result"]["isError"].is_null(), "{result}");
    let notebook: Value = serde_json::from_slice(&std::fs::read(notebook).unwrap()).unwrap();
    assert_eq!(notebook["cells"][0]["source"], json!(["print(42)"]));
    for path in ["blocked.txt", "review.txt"] {
        let denied = call("Read", json!({"file_path":path}));
        assert_eq!(denied["result"]["isError"], true, "{denied}");
        assert!(!denied.to_string().contains("fixture"), "{denied}");
    }
    let denied = call(
        "Write",
        json!({"file_path":"blocked.txt","content":"changed"}),
    );
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("blocked.txt")).unwrap(),
        "blocked fixture"
    );
    assert_eq!(call("Unknown", json!({}))["error"]["code"], -32602);
    stream.finish();
}
