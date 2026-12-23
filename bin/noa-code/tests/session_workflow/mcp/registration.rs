use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn mcp_add_persists_remote_transport_urls_and_headers() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    for transport in ["http", "sse"] {
        let name = format!("server-{transport}");
        let output = noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(&workspace.0)
            .args([
                "mcp",
                "add",
                "--transport",
                transport,
                "--header",
                "X-Fixture: demonstration",
                "--scope",
                "user",
                &name,
                "https://example.test/mcp",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let saved: Value =
        serde_json::from_slice(&std::fs::read(config.path(".claude.json")).unwrap()).unwrap();
    assert_eq!(
        saved["mcpServers"],
        json!({
            "server-http": {"type":"http","url":"https://example.test/mcp","headers":{"X-Fixture":"demonstration"}},
            "server-sse": {"type":"sse","url":"https://example.test/mcp","headers":{"X-Fixture":"demonstration"}}
        })
    );
}

#[test]
fn mcp_add_parses_registration_options_on_both_sides_of_the_name() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let add = |args: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(&workspace.0)
            .args(["mcp", "add"])
            .args(args)
            .output()
            .unwrap()
    };
    let stdio = add(&[
        "--scope",
        "local",
        "fixture",
        "--scope",
        "project",
        "-e",
        "A=first",
        "B=two=2",
        "--env",
        "A=last",
        "--",
        "fixture-command",
        "--scope",
        "user",
        "-e",
        "A=child",
        "--",
    ]);
    assert!(stdio.status.success(), "{:?}", text(&stdio));
    let project: Value =
        serde_json::from_slice(&std::fs::read(workspace.path(".mcp.json")).unwrap()).unwrap();
    assert_eq!(
        project["mcpServers"],
        json!({"fixture": {
            "type":"stdio", "command":"fixture-command", "env":{"A":"last","B":"two=2"},
            "args":["--scope","user","-e","A=child","--"]
        }})
    );

    let http = add(&[
        "remote",
        "https://example.invalid/mcp",
        "-t",
        "streamable-http",
        "-s",
        "user",
        "-H",
        "X-One: a",
        "X-Two: b",
        "--header=X-Three: c",
        "--client-id=fixture-client",
        "--callback-port",
        "49152",
    ]);
    assert!(http.status.success(), "{:?}", text(&http));
    let default = add(&[
        "--scope",
        "user",
        "default",
        "https://example.invalid/mcp?key=fixture",
    ]);
    assert!(default.status.success(), "{:?}", text(&default));
    assert!(text(&default).1.contains("--transport http or sse"));
    assert!(!text(&default).1.contains("key=fixture"));
    let explicit = add(&[
        "-s",
        "user",
        "-t",
        "stdio",
        "explicit",
        "https://example.invalid/mcp",
    ]);
    assert!(explicit.status.success(), "{:?}", text(&explicit));
    assert!(text(&explicit).1.is_empty(), "{:?}", text(&explicit));
    let saved = std::fs::read(config.path(".claude.json")).unwrap();
    let user: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        user["mcpServers"]["remote"],
        json!({
            "type":"http", "url":"https://example.invalid/mcp",
            "headers":{"X-One":"a","X-Two":"b","X-Three":"c"},
            "oauth":{"clientId":"fixture-client","callbackPort":49152}
        })
    );
    assert_eq!(user["mcpServers"]["default"]["type"], "stdio");
    assert_eq!(user["mcpServers"]["explicit"]["type"], "stdio");

    for args in [
        &["-s", "user", "unknown", "fixture-command", "--typo"][..],
        &["-s", "user", "missing", "-e", "A=value", "--"],
        &[
            "-s",
            "user",
            "bad-env",
            "-e",
            "MISSING_EQUALS",
            "--",
            "fixture-command",
        ],
    ] {
        let output = add(args);
        assert!(!output.status.success(), "{args:?}: {:?}", text(&output));
        assert_eq!(std::fs::read(config.path(".claude.json")).unwrap(), saved);
    }
}

#[test]
fn mcp_empty_remote_urls_are_listed_as_unconfigured_without_running_helpers() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("NOA_MCP_FIXTURE_EMPTY_URL", "")
            .current_dir(&workspace.0)
            .args(args)
            .output()
            .unwrap()
    };
    for (name, kind, url, scope) in [
        ("http", "http", "", "user"),
        ("sse", "sse", " \t", "user"),
        ("socket", "ws", "", "user"),
        ("project", "http", "", "project"),
        ("expanded", "http", "${NOA_MCP_FIXTURE_EMPTY_URL}", "user"),
    ] {
        let definition = json!({
            "type":kind, "url":url, "headersHelper":"touch unexpected-helper; printf '{}'"
        });
        let added = run(&[
            "mcp",
            "add-json",
            "-s",
            scope,
            name,
            &definition.to_string(),
        ]);
        assert!(added.status.success(), "{name}: {:?}", text(&added));
    }
    for definition in [r#"{"type":"http"}"#, r#"{"type":"ws","url":"bad"}"#] {
        assert!(
            !run(&["mcp", "add-json", "invalid", definition])
                .status
                .success()
        );
    }
    let listed = run(&["mcp", "list"]);
    assert!(listed.status.success(), "{:?}", text(&listed));
    let (stdout, _) = text(&listed);
    for name in ["http", "sse", "socket"] {
        assert!(
            stdout.contains(&format!(
                "{name}  not configured · No URL configured for this server"
            )),
            "{stdout}"
        );
    }
    assert!(
        stdout.contains("project  disabled · Project approval required"),
        "{stdout}"
    );
    assert!(
        stdout.contains("expanded  failed · MCP server URL expanded to an empty string"),
        "{stdout}"
    );
    let get = run(&["mcp", "get", "socket"]);
    assert!(
        get.status.success() && text(&get).0.contains("socket  not configured"),
        "{:?}",
        text(&get)
    );
    let sign_in = run(&["mcp", "login", "http", "--no-browser"]);
    assert!(
        !sign_in.status.success()
            && text(&sign_in)
                .1
                .contains("No URL configured for this server"),
        "{:?}",
        text(&sign_in)
    );
    assert!(!workspace.path("unexpected-helper").exists());
}

#[test]
fn mcp_config_warnings_name_fields_and_missing_variables_without_disclosing_values() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!("printf '%s\\n' \"$@\" \"$CHILD_INPUT\" > inputs\n{MCP_STDIO_FIXTURE}"),
    )
    .unwrap();
    std::fs::write(
        config.path(".claude.json"),
        json!({"mcpServers":{
            "stdio":{"command":"sh", "args":[
                script, "${NOA_MCP_FIXTURE_ARG}", " io-fixture-value ",
                "${NOA_MCP_FIXTURE_DEFAULT:-default}", "${NOA_MCP_FIXTURE_SET_EMPTY:-unused}"
            ], "env":{"CHILD_INPUT":"${NOA_MCP_FIXTURE_CHILD}","PADDED_KEY ":"fixture-key-value"}},
            "remote":{"type":"http","url":" ","headers":{
                "Authorization":" Bearer fixture-header-value ",
                "X-Unset":"${NOA_MCP_FIXTURE_HEADER}", "X-Provider":"${ANTHROPIC_API_KEY}"
            }},
            "typo":{"command":" sh"}
        }})
        .to_string(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env_remove("NOA_MCP_FIXTURE_ARG")
            .env_remove("NOA_MCP_FIXTURE_CHILD")
            .env_remove("NOA_MCP_FIXTURE_HEADER")
            .env_remove("NOA_MCP_FIXTURE_DEFAULT")
            .env_remove("ANTHROPIC_API_KEY")
            .env("NOA_MCP_FIXTURE_SET_EMPTY", "")
            .current_dir(&workspace.0)
            .args(args)
            .output()
            .unwrap()
    };
    let listed = run(&["mcp", "list"]);
    assert!(listed.status.success(), "{:?}", text(&listed));
    let (stdout, stderr) = text(&listed);
    assert!(stdout.contains("mcp__stdio__lookup"), "{stdout}");
    assert!(
        stdout.contains("Leading or trailing whitespace in: args[2], env.PADDED_KEY"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Leading or trailing whitespace in: headers.Authorization, url"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Leading or trailing whitespace in: command"),
        "{stdout}"
    );
    assert!(
        stdout
            .contains("Missing environment variables: NOA_MCP_FIXTURE_ARG, NOA_MCP_FIXTURE_CHILD"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Missing environment variables: NOA_MCP_FIXTURE_HEADER"),
        "{stdout}"
    );
    for private in [
        "io-fixture-value",
        "fixture-key-value",
        "fixture-header-value",
        "ANTHROPIC_API_KEY",
        "NOA_MCP_FIXTURE_DEFAULT",
        "NOA_MCP_FIXTURE_SET_EMPTY",
    ] {
        assert!(
            !stdout.contains(private) && !stderr.contains(private),
            "{private}: {stdout}\n{stderr}"
        );
    }
    let inputs = std::fs::read_to_string(workspace.path("inputs")).unwrap();
    assert_eq!(
        inputs,
        "${NOA_MCP_FIXTURE_ARG}\n io-fixture-value \ndefault\n\n${NOA_MCP_FIXTURE_CHILD}\n"
    );
    let get = run(&["mcp", "get", "remote"]);
    assert!(get.status.success(), "{:?}", text(&get));
    assert!(
        text(&get)
            .0
            .contains("Missing environment variables: NOA_MCP_FIXTURE_HEADER")
    );
    assert!(!text(&get).0.contains("NOA_MCP_FIXTURE_CHILD"));
}

#[test]
fn mcp_scope_conflicts_report_selected_config_and_reserved_names_are_skipped() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let script = workspace.path("server.sh");
    std::fs::write(
        &script,
        format!("printf '%s\\n' \"$2\" >> \"$1\"\n{MCP_STDIO_FIXTURE}"),
    )
    .unwrap();
    let run = |args: &[&str]| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .current_dir(&workspace.0)
            .args(args)
            .output()
            .unwrap()
    };
    for name in ["workspace", "claude-in-chrome", "computer-use"] {
        let output = run(&["mcp", "add", name, "--", "false"]);
        assert!(
            !output.status.success() && text(&output).1.contains("reserved MCP server name"),
            "{:?}",
            text(&output)
        );
    }
    let add_json = run(&["mcp", "add-json", "workspace", r#"{"command":"false"}"#]);
    assert!(
        !add_json.status.success() && text(&add_json).1.contains("reserved MCP server name"),
        "{:?}",
        text(&add_json)
    );
    assert!(!config.path(".claude.json").exists());

    let project = workspace.0.canonicalize().unwrap();
    let stdio = |scope| json!({"command":"sh","args":[script,"started",scope]});
    let equivalent =
        |value| json!({"command":"sh","args":[script,"same-started","same"],"env":{"SCOPE":value}});
    let forbidden = json!({"command":"touch","args":["unexpected-reserved-server"]});
    std::fs::write(config.path(".claude.json"), json!({
        "mcpServers":{
            "choice":stdio("user"), "same":equivalent("user"), "workspace":forbidden,
            "endpoint":{"type":"http","url":"https://example.invalid/mcp?key=fixture-user-query"}
        },
        "projects":{(project.to_str().unwrap()):{
            "disabledMcpServers":["endpoint"],
            "mcpServers":{
                "choice":stdio("local"), "same":equivalent("local"), "computer-use":forbidden,
                "endpoint":{"type":"http","url":"https://example.invalid/mcp?key=fixture-local-query"}
            }
        }}
    }).to_string()).unwrap();
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{
            "choice":stdio("project"), "Claude Browser":forbidden
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        config.path("settings.json"),
        r#"{"enabledMcpjsonServers":["choice","Claude Browser"]}"#,
    )
    .unwrap();

    let listed = run(&["mcp", "list"]);
    assert!(listed.status.success(), "{:?}", text(&listed));
    let (stdout, stderr) = text(&listed);
    assert!(stdout.contains("choice  connected\n  Warning: Different endpoints are configured in these scopes: user, project, local. Using the local configuration."), "{stdout}");
    assert!(
        stdout.contains("same  connected\n  mcp__same__lookup"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Different endpoints are configured in these scopes: user, local."),
        "{stdout}"
    );
    for reserved in ["workspace", "computer-use", "Claude Browser"] {
        assert!(
            stdout.contains(&format!("{reserved:?} is a reserved MCP server name")),
            "{stdout}"
        );
    }
    for private in ["fixture-user-query", "fixture-local-query"] {
        assert!(!stdout.contains(private) && !stderr.contains(private));
    }
    assert!(!workspace.path("unexpected-reserved-server").exists());
    assert_eq!(
        std::fs::read_to_string(workspace.path("started")).unwrap(),
        "local\n"
    );

    for (scope, name) in [("local", "choice"), ("user", "workspace")] {
        let removed = run(&["mcp", "remove", "-s", scope, name]);
        assert!(removed.status.success(), "{:?}", text(&removed));
    }
    let get = run(&["mcp", "get", "choice"]);
    assert!(
        get.status.success() && text(&get).0.contains("Using the project configuration."),
        "{:?}",
        text(&get)
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("started")).unwrap(),
        "local\nproject\n"
    );
}

#[test]
fn sdk_mcp_explicit_config_skips_reserved_names() {
    let workspace = Workspace::new();
    let forbidden = json!({"command":"touch","args":["unexpected-reserved-server"]});
    let config = json!({"mcpServers":{
        "workspace":forbidden,
        "Claude Preview":forbidden,
        "WORKSPACE":{"type":"http","url":""}
    }})
    .to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &["--strict-mcp-config", "--mcp-config", &config],
    );
    let status = stream.control("status", json!({"subtype":"mcp_status"}));
    assert_eq!(
        status["response"]["mcpServers"],
        json!([
            {"name":"WORKSPACE","status":"pending","scope":"dynamic","source":"dynamic"}
        ])
    );
    stream.finish();
    assert!(!workspace.path("unexpected-reserved-server").exists());
}
