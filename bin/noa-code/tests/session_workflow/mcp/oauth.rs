use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

#[test]
fn terminal_mcp_oauth_menu_respects_explicit_authorization() {
    for static_header in [false, true] {
        let workspace = Workspace::new();
        let config = Workspace::new();
        let server = FakeAnthropic::serving(vec![
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Bearer\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),
        ]);
        let mut definition = json!({"type":"http","url":format!("{}/mcp", server.base)});
        if static_header {
            definition["headers"] = json!({"Authorization":"Bearer synthetic-header"});
        }
        std::fs::write(
            config.path(".claude.json"),
            json!({"mcpServers":{"fixture":definition}}).to_string(),
        )
        .unwrap();
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0)
            .env("TERM", "xterm")
            .env("ANTHROPIC_API_KEY", "synthetic-model-key")
            .env("CLAUDE_AX_SCREEN_READER", "1")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env("MCP_CONNECTION_NONBLOCKING", "0")
            .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
        let menu_ready = "Press Enter to submit or Escape to cancel: \x1b[?2004h";
        let output = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions"],
            &[
                ("you: ", "/mcp\r"),
                (menu_ready, "1\r"),
                (menu_ready, "\x1b"),
                (menu_ready, "\x1b"),
                ("you: ", "/exit\r"),
            ],
            true,
        );
        let terminal = text(&output).1;
        assert!(output.status.success(), "{terminal}");
        assert_eq!(
            terminal.contains("1. Authenticate"),
            !static_header,
            "{terminal}"
        );
        assert!(!terminal.contains("Clear authentication"));
        assert!(!terminal.contains("synthetic-header"));
        if static_header {
            assert!(
                terminal.contains("rejected the configured Authorization header"),
                "{terminal}"
            );
        }
    }
}

#[test]
fn mcp_oauth_scope_challenge_requires_sign_in_for_oauth_servers() {
    let rpc = |id, result| {
        let body = json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    };
    for (authorization, challenge, expects_sign_in) in [
        (
            None,
            "Bearer error=insufficient_scope, scope=\"reports:write\"",
            true,
        ),
        (
            Some("Bearer fixture-header"),
            "Bearer error=insufficient_scope, scope=\"reports:write\"",
            false,
        ),
        (
            None,
            "Basic error=insufficient_scope, scope=\"reports:write\"",
            false,
        ),
    ] {
        let workspace = Workspace::new();
        let config = Workspace::new();
        let remote = FakeAnthropic::serving(vec![
            rpc(
                1,
                json!({"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}),
            ),
            "HTTP/1.1 202 Accepted\r\nConnection: close\r\nContent-Length: 0\r\n\r\n".into(),
            rpc(
                2,
                json!({"tools":[{"name":"export","inputSchema":{"type":"object"}}]}),
            ),
            format!(
                "HTTP/1.1 403 Forbidden\r\nWWW-Authenticate: {challenge}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
            ),
        ]);
        let mut definition = json!({"type":"http","url":format!("{}/mcp", remote.base)});
        if let Some(authorization) = authorization {
            definition["headers"] = json!({"Authorization":authorization});
        }
        std::fs::write(
            config.path(".claude.json"),
            json!({"mcpServers":{"fixture":definition}}).to_string(),
        )
        .unwrap();
        let gateway = FakeAnthropic::serving(vec![
            tool_batch([("export", "mcp__fixture__export", json!({}))]),
            reply("The export requires approval.", "end_turn"),
        ]);
        let command = || {
            let mut command = noa_code_command(Some(&gateway), None);
            command
                .current_dir(&workspace.0)
                .env("CLAUDE_CONFIG_DIR", &config.0)
                .env("XDG_STATE_HOME", &workspace.0)
                .env("ENABLE_TOOL_SEARCH", "false")
                .env("MCP_DISCOVERY_CACHE", "1")
                .env("MCP_PROTOCOL_NEGOTIATION", "legacy");
            command
        };
        let output = command()
            .args([
                "-p",
                "--allowedTools=mcp__fixture__export",
                "Export the report.",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let requests = gateway.requests();
        let result = requests[1]["messages"].to_string();
        assert_eq!(
            result.contains("needs additional permissions"),
            expects_sign_in,
            "{result}"
        );
        assert_eq!(
            result.contains("reports:write"),
            expects_sign_in,
            "{result}"
        );
        let private = workspace.path("noa-code/mcp-oauth-v1/fixture.json");
        assert_eq!(private.exists(), expects_sign_in);
        if expects_sign_in {
            let output = command().args(["mcp", "list"]).output().unwrap();
            let (stdout, stderr) = text(&output);
            assert!(
                output.status.success()
                    && stdout.contains("needs-auth")
                    && stdout.contains("reports:write"),
                "{stdout}\n{stderr}"
            );
            let removed = command()
                .args(["mcp", "remove", "fixture", "--scope", "user"])
                .output()
                .unwrap();
            assert!(removed.status.success(), "{:?}", text(&removed));
            assert!(!private.exists());
        }
        let methods: Vec<_> = remote
            .requests()
            .into_iter()
            .map(|request| request["method"].clone())
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call"
            ]
        );
    }
}

#[test]
fn mcp_oauth_private_client_registration_is_scoped_and_removed_with_the_server() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = workspace.path("config");
    let state = workspace.path("state");
    let client = "fixture-client";
    let url = "http://127.0.0.1:9/mcp";
    let user_value = "synthetic-user-value";
    let local_value = "synthetic-local-value";
    let run = |arguments: &[&str], password: Option<&str>| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &state)
            .env_remove("MCP_CLIENT_SECRET")
            .args(arguments);
        if let Some(password) = password {
            command.env("MCP_CLIENT_SECRET", password);
        }
        let output = command.output().unwrap();
        let (stdout, stderr) = text(&output);
        assert!(
            ![user_value, local_value]
                .into_iter()
                .any(|value| stdout.contains(value) || stderr.contains(value))
        );
        output
    };
    let add = [
        "mcp",
        "add",
        "--scope",
        "user",
        "--transport",
        "http",
        "fixture",
        url,
        "--client-id",
        client,
        "--client-secret",
    ];
    assert!(run(&add, Some(user_value)).status.success());
    let definition = json!({"type":"http","url":url,"oauth":{"clientId":client}}).to_string();
    assert!(
        run(
            &["mcp", "add-json", "fixture", &definition, "--client-secret"],
            Some(local_value),
        )
        .status
        .success()
    );
    let configuration = std::fs::read_to_string(config.join(".claude.json")).unwrap();
    assert!(!configuration.contains(user_value) && !configuration.contains(local_value));
    let saved = state.join("noa-code/mcp-oauth-v1/fixture.json");
    let private = || std::fs::read_to_string(&saved).unwrap();
    assert_eq!(
        std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(private().contains(user_value) && private().contains(local_value));
    assert!(run(&["mcp", "logout", "fixture"], None).status.success());
    assert!(private().contains(user_value) && private().contains(local_value));
    assert!(
        run(&["mcp", "remove", "--scope", "local", "fixture"], None)
            .status
            .success()
    );
    assert!(private().contains(user_value) && !private().contains(local_value));
    assert!(!run(&add, Some(local_value)).status.success());
    assert!(private().contains(user_value) && !private().contains(local_value));
    assert!(
        run(&["mcp", "remove", "--scope", "user", "fixture"], None)
            .status
            .success()
    );
    assert!(!saved.exists());
}

#[test]
fn mcp_remove_clears_saved_oauth_for_the_removed_scope_even_without_its_url() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = Workspace::new();
    let other_profile = Workspace::new();
    let other_project = Workspace::new();
    let project = workspace.0.canonicalize().unwrap();
    let profile = config.0.canonicalize().unwrap();
    let declaration = json!({"type":"http", "url":"${NOA_REMOVED_FIXTURE_MCP_URL}"});
    let settings = json!({
        "mcpServers": {"fixture":declaration},
        "projects": {(project.to_str().unwrap()):{"mcpServers":{"fixture":declaration}}}
    });
    std::fs::write(config.path(".claude.json"), settings.to_string()).unwrap();
    std::fs::write(
        workspace.path(".mcp.json"),
        json!({"mcpServers":{"fixture":declaration}}).to_string(),
    )
    .unwrap();

    let dir = workspace.path("noa-code/mcp-oauth-v1");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let state = dir.join("fixture.json");
    let token_key = |profile: &Path, source, project: Value, url| {
        json!([profile, source, project, url, null, null, null, null]).to_string()
    };
    let user = token_key(
        &profile,
        "user",
        Value::Null,
        "https://one.example.invalid/mcp",
    );
    let old_user = token_key(
        &profile,
        "user",
        Value::Null,
        "https://previous.example.invalid/mcp",
    );
    let local = token_key(
        &profile,
        "local",
        json!(project),
        "https://one.example.invalid/mcp",
    );
    let project_scope = token_key(
        &profile,
        "project",
        json!(project),
        "https://one.example.invalid/mcp",
    );
    let unrelated_local = token_key(
        &profile,
        "local",
        json!(other_project.0),
        "https://one.example.invalid/mcp",
    );
    let unrelated_profile = token_key(
        &other_profile.0,
        "user",
        Value::Null,
        "https://one.example.invalid/mcp",
    );
    let registered = format!(
        "registered:{}",
        json!([[profile, "user", null], "fixture-client-marker"])
    );
    let mut data = serde_json::Map::new();
    for key in [
        &user,
        &old_user,
        &local,
        &project_scope,
        &unrelated_local,
        &unrelated_profile,
    ] {
        data.insert(
            key.clone(),
            json!({"access_token":"synthetic-fixture-token"}),
        );
        data.insert(format!("scope:{key}"), json!({"scope":"read:reports"}));
    }
    data.insert(
        registered.clone(),
        json!({"bound_to":old_user,"password":"synthetic-fixture-client"}),
    );
    let original = Value::Object(data);
    std::fs::write(&state, original.to_string()).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o600)).unwrap();

    let remove = |scope: &str| {
        noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env_remove("NOA_REMOVED_FIXTURE_MCP_URL")
            .current_dir(&workspace.0)
            .args(["mcp", "remove", "--scope", scope, "fixture"])
            .output()
            .unwrap()
    };
    std::fs::write(&state, "unreadable-json-fixture").unwrap();
    let failed = remove("user");
    assert!(
        !failed.status.success() && text(&failed).1.contains("Invalid MCP OAuth storage"),
        "{:?}",
        text(&failed)
    );
    let remaining: Value =
        serde_json::from_slice(&std::fs::read(config.path(".claude.json")).unwrap()).unwrap();
    assert_eq!(remaining, settings);
    std::fs::write(&state, original.to_string()).unwrap();

    let read_state = || serde_json::from_slice::<Value>(&std::fs::read(&state).unwrap()).unwrap();
    let removed = remove("user");
    assert!(removed.status.success(), "{:?}", text(&removed));
    let saved = read_state();
    for key in [&user, &old_user] {
        assert!(saved.get(key).is_none());
        assert!(saved.get(format!("scope:{key}")).is_none());
    }
    assert!(saved.get(&registered).is_none());
    for key in [&local, &project_scope, &unrelated_local, &unrelated_profile] {
        assert_eq!(saved[key], original[key]);
        assert_eq!(
            saved[format!("scope:{key}")],
            original[format!("scope:{key}")]
        );
    }
    for scope in ["local", "project"] {
        let removed = remove(scope);
        assert!(removed.status.success(), "{:?}", text(&removed));
        assert!(!text(&removed).0.contains("synthetic-fixture-token"));
    }
    let saved = read_state();
    assert_eq!(saved.as_object().unwrap().len(), 4);
    assert_eq!(saved[&unrelated_local], original[&unrelated_local]);
    assert_eq!(saved[&unrelated_profile], original[&unrelated_profile]);
}
