use crate::support::messages::initialize;
use crate::support::messages::tools;
use crate::support::server::accept;
use crate::support::server::respond;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};

#[test]
fn mcp_oauth_login_refresh_and_logout() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let address = base.clone();
    let server = std::thread::spawn(move || serve_oauth_lifecycle(&listener, &address));
    let workspace = noa_code_tools::tempdir().unwrap();
    let config = workspace.path().join("config");
    let state = workspace.path().join("state");
    std::fs::create_dir(&config).unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_noa-code"));
        command
            .current_dir(workspace.path())
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &state)
            .env("MCP_PROTOCOL_NEGOTIATION", "legacy")
            .env("MCP_TIMEOUT", "8000");
        command
    };
    let definition = format!("{base}/mcp");
    let added = command()
        .args([
            "mcp",
            "add",
            "--transport",
            "http",
            "--scope",
            "user",
            "fixture",
            &definition,
            "--callback-port",
            "32178",
            "--header",
            "X-MCP-Gateway: demo",
        ])
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
    sign_in_with_pasted_callback(command());
    let status = command().args(["mcp", "list"]).output().unwrap();
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("remote_lookup"));
    let config_path = config.join(".claude.json");
    let original = std::fs::read(&config_path).unwrap();
    let mut value: Value = serde_json::from_slice(&original).unwrap();
    let server_definition = &mut value["mcpServers"]["fixture"];
    server_definition["headers"]["Authorization"] = json!("Bearer configured-fixture");
    server_definition["headersHelper"] = json!(concat!(
        "printf 'helper\n' >> logout-helper-runs; ",
        r#"printf '%s' '{"Authorization":"Bearer helper-fixture","X-MCP-Gateway-Dynamic":"after-refresh"}'"#
    ));
    std::fs::write(&config_path, value.to_string()).unwrap();
    let logout = command()
        .args(["mcp", "logout", "fixture"])
        .output()
        .unwrap();
    assert!(logout.status.success());
    assert!(logout.stderr.is_empty(), "{:?}", logout.stderr);
    let repeated = command()
        .args(["mcp", "logout", "fixture"])
        .output()
        .unwrap();
    assert!(repeated.status.success());
    assert!(String::from_utf8_lossy(&repeated.stdout).contains("no saved OAuth sign-in"));
    assert_eq!(
        std::fs::read_to_string(config.join("logout-helper-runs")).unwrap(),
        "helper\n"
    );
    let mut after: Value = serde_json::from_slice(&original).unwrap();
    after["mcpServers"]["fixture"]["headersHelper"] =
        json!(r#"printf '%s' '{"X-MCP-Gateway-Dynamic":"after-logout"}'"#);
    std::fs::write(&config_path, after.to_string()).unwrap();
    let status = command().args(["mcp", "list"]).output().unwrap();
    assert!(status.status.success());
    let report = String::from_utf8_lossy(&status.stdout);
    assert!(report.contains("requires authentication"), "{report}");
    server.join().unwrap();
}

fn reply_json(socket: TcpStream, body: Value) {
    respond(
        socket,
        "200 OK",
        "Content-Type: application/json\r\n",
        &body.to_string(),
    );
}

fn serve_oauth_lifecycle(listener: &TcpListener, address: &str) {
    let challenge = format!(
        "WWW-Authenticate: Bearer resource_metadata=\"{address}/resource\", scope=\"read tools\"\r\n"
    );
    serve_sign_in(listener, address, &challenge);
    serve_refreshed_session(listener, &challenge);
    serve_revocation(listener, address);
    let (request, socket) = accept(listener);
    assert_eq!(request.path, "/mcp");
    assert!(!request.headers.contains_key("authorization"));
    assert_eq!(request.headers["x-mcp-gateway-dynamic"], "after-logout");
    respond(socket, "401 Unauthorized", &challenge, "");
}

fn serve_sign_in(listener: &TcpListener, address: &str, challenge: &str) {
    let (request, socket) = accept(listener);
    assert_eq!(request.path, "/mcp");
    assert!(!request.headers.contains_key("authorization"));
    respond(socket, "401 Unauthorized", challenge, "");
    let (request, socket) = accept(listener);
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("GET", "/resource")
    );
    assert_eq!(request.headers["x-mcp-gateway"], "demo");
    reply_json(
        socket,
        json!({
            "resource":format!("{address}/mcp"),"authorization_servers":[address],"scopes_supported":["unsolicited"]
        }),
    );
    let (request, socket) = accept(listener);
    assert_eq!(request.path, "/.well-known/oauth-authorization-server");
    reply_json(
        socket,
        json!({
            "issuer": address, "authorization_endpoint":format!("{address}/authorize"),
            "token_endpoint":format!("{address}/token"), "registration_endpoint":format!("{address}/register"),
            "code_challenge_methods_supported":["S256"],
        }),
    );
    let (request, socket) = accept(listener);
    assert_eq!(request.path, "/register");
    assert_eq!(
        request.body["redirect_uris"],
        json!(["http://localhost:32178/callback"])
    );
    reply_json(
        socket,
        json!({"client_id":"fixture-client","token_endpoint_auth_method":"none"}),
    );
    let (request, socket) = accept(listener);
    assert_eq!(request.path, "/token");
    let form = reqwest::Url::parse(&format!(
        "http://localhost/?{}",
        request.body.as_str().unwrap()
    ))
    .unwrap()
    .query_pairs()
    .into_owned()
    .collect::<BTreeMap<_, _>>();
    assert_eq!(form["grant_type"], "authorization_code");
    assert_eq!(form["client_id"], "fixture-client");
    assert!(form["code_verifier"].len() >= 43);
    assert_eq!(form["resource"], format!("{address}/mcp"));
    reply_json(
        socket,
        json!({
            "access_token":"first-fixture-token","refresh_token":"first-fixture-refresh",
            "token_type":"Bearer","expires_in":3600
        }),
    );
}

fn serve_refreshed_session(listener: &TcpListener, challenge: &str) {
    let (request, socket) = accept(listener);
    assert_eq!(request.path, "/mcp");
    assert_eq!(
        request.headers["authorization"],
        "Bearer first-fixture-token"
    );
    respond(socket, "401 Unauthorized", challenge, "");
    let (request, socket) = accept(listener);
    assert_eq!(request.path, "/token");
    assert!(!request.headers.contains_key("authorization"));
    let form = request.body.as_str().unwrap();
    assert!(form.contains("grant_type=refresh_token"));
    assert!(form.contains("refresh_token=first-fixture-refresh"));
    reply_json(
        socket,
        json!({
            "access_token":"second-fixture-token","refresh_token":"second-fixture-refresh",
            "token_type":"Bearer","expires_in":3600
        }),
    );
    for (method, result) in [
        ("initialize", initialize("2025-11-25")),
        ("notifications/initialized", Value::Null),
        ("tools/list", tools()),
    ] {
        let (request, socket) = accept(listener);
        assert_eq!(
            request.headers["authorization"],
            "Bearer second-fixture-token"
        );
        assert_eq!(request.body["method"], method);
        if result.is_null() {
            respond(socket, "202 Accepted", "", "");
        } else {
            reply_json(
                socket,
                json!({"jsonrpc":"2.0","id":request.body["id"],"result":result}),
            );
        }
    }
}

fn serve_revocation(listener: &TcpListener, address: &str) {
    let (request, socket) = accept(listener);
    assert_eq!(
        (request.method.as_str(), request.path.as_str()),
        ("GET", "/.well-known/oauth-authorization-server")
    );
    assert_eq!(request.headers["x-mcp-gateway"], "demo");
    assert_eq!(request.headers["x-mcp-gateway-dynamic"], "after-refresh");
    assert!(!request.headers.contains_key("authorization"));
    reply_json(
        socket,
        json!({
            "issuer": address,
            "token_endpoint":format!("{address}/token"),
            "revocation_endpoint":format!("{address}/revoke"),
        }),
    );
    for (kind, token) in [
        ("refresh_token", "second-fixture-refresh"),
        ("access_token", "second-fixture-token"),
    ] {
        let (request, socket) = accept(listener);
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("POST", "/revoke")
        );
        assert!(!request.headers.contains_key("authorization"));
        assert_eq!(request.headers["x-mcp-gateway"], "demo");
        assert_eq!(request.headers["x-mcp-gateway-dynamic"], "after-refresh");
        let form = reqwest::Url::parse(&format!(
            "http://localhost/?{}",
            request.body.as_str().unwrap()
        ))
        .unwrap();
        assert_eq!(
            form.query_pairs().into_owned().collect::<BTreeMap<_, _>>(),
            [
                ("client_id", "fixture-client"),
                ("token", token),
                ("token_type_hint", kind),
            ]
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .into_iter()
            .collect()
        );
        respond(socket, "200 OK", "", "");
    }
}

fn sign_in_with_pasted_callback(mut command: Command) {
    let mut login = command
        .args(["mcp", "login", "fixture", "--no-browser"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(login.stderr.take().unwrap());
    let url = loop {
        let mut line = String::new();
        assert_ne!(
            stderr.read_line(&mut line).unwrap(),
            0,
            "OAuth sign-in ended before offering a URL"
        );
        if let Ok(url) = reqwest::Url::parse(line.trim()) {
            break url;
        }
    };
    let fields: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(fields["client_id"], "fixture-client");
    assert_eq!(fields["code_challenge_method"], "S256");
    assert_eq!(fields["scope"], "read tools");
    assert_eq!(fields["code_challenge"].len(), 43);
    let mut callback = reqwest::Url::parse(&fields["redirect_uri"]).unwrap();
    callback
        .query_pairs_mut()
        .append_pair("code", "fixture-code")
        .append_pair("state", &fields["state"]);
    writeln!(login.stdin.take().unwrap(), "{callback}").unwrap();
    let output = login.wait_with_output().unwrap();
    assert!(output.status.success(), "OAuth sign-in failed");
}

#[test]
fn mcp_oauth_logout_skips_resource_gateway_headers_at_a_different_origin() {
    use std::os::unix::fs::PermissionsExt;

    let auth_server = TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", auth_server.local_addr().unwrap());
    let resource_server = TcpListener::bind("127.0.0.1:0").unwrap();
    let resource = format!("http://{}/mcp", resource_server.local_addr().unwrap());
    let server_issuer = issuer.clone();
    let responder = std::thread::spawn(move || {
        let (request, socket) = accept(&auth_server);
        assert_eq!(request.path, "/.well-known/oauth-authorization-server");
        assert!(!request.headers.contains_key("x-mcp-gateway"));
        let manifest = json!({
            "issuer":server_issuer,
            "token_endpoint":format!("{server_issuer}/token"),
            "revocation_endpoint":format!("{server_issuer}/revoke")
        });
        respond(
            socket,
            "200 OK",
            "Content-Type: application/json\r\n",
            &manifest.to_string(),
        );
        let (request, socket) = accept(&auth_server);
        assert_eq!(request.path, "/revoke");
        assert!(!request.headers.contains_key("authorization"));
        assert!(!request.headers.contains_key("x-mcp-gateway"));
        let body = request.body.as_str().unwrap();
        assert!(
            body.contains("token=fixture-access") && body.contains("token_type_hint=access_token")
        );
        respond(socket, "200 OK", "", "");
    });
    let workspace = noa_code_tools::tempdir().unwrap();
    let directory = workspace.path().canonicalize().unwrap();
    let state = directory.join("noa-code/mcp-oauth-v1");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    let key = json!([directory, "user", null, resource, null, null, null, null]).to_string();
    let private = state.join("fixture.json");
    std::fs::write(
        &private,
        json!({key:{
            "issuer":issuer,
            "token_endpoint":format!("{issuer}/token"),
            "access_token":"fixture-access",
            "client_id":"fixture-client"
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        directory.join(".claude.json"),
        json!({
            "mcpServers":{"fixture":{
                "type":"http", "url":resource,
                "headers":{"X-MCP-Gateway":"synthetic-fixture"},
                "headersHelper":"touch unexpected-helper; exit 1"
            }}
        })
        .to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_noa-code"))
        .current_dir(&directory)
        .env("CLAUDE_CONFIG_DIR", &directory)
        .env("XDG_STATE_HOME", &directory)
        .args(["mcp", "logout", "fixture"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    assert!(!directory.join("unexpected-helper").exists());
    assert!(!private.exists());
    responder.join().unwrap();
}
