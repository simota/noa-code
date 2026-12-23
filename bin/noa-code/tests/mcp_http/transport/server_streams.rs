use crate::support::messages::initialize;
use crate::support::messages::rpc;
use crate::support::messages::tools;
use crate::support::server::Request;
use crate::support::server::accept;
use crate::support::server::chunk;
use crate::support::server::respond;
use crate::support::server::sse;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn modern_http_resubscribes_and_refetches_tools_after_an_interrupted_stream() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (release, ready) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (discover, socket) = accept(&listener);
        assert_eq!(discover.body["method"], "server/discover");
        let reply = |socket, request: &Request, result| {
            respond(
                socket,
                "200 OK",
                "Content-Type: application/json\r\n",
                &rpc(&request.body["id"], result),
            );
        };
        reply(
            socket,
            &discover,
            json!({"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":true}}}),
        );
        let list_reply = |socket, request: &Request, name: &str| {
            assert_eq!(request.body["method"], "tools/list");
            reply(
                socket,
                request,
                json!({"tools":[{"name":name,"inputSchema":{"type":"object"}}]}),
            );
        };
        let acknowledge = |request: &Request, socket: &mut TcpStream| {
            assert_eq!(request.method, "POST");
            assert_eq!(request.headers["mcp-method"], "subscriptions/listen");
            assert_eq!(request.headers["mcp-protocol-version"], "2026-07-28");
            assert!(!request.headers.contains_key("mcp-session-id"));
            assert!(!request.headers.contains_key("last-event-id"));
            assert_eq!(request.body["method"], "subscriptions/listen");
            assert_eq!(
                request.body["params"]["notifications"],
                json!({"toolsListChanged":true})
            );
            let ack = json!({"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{
                "notifications":{"toolsListChanged":true},
                "_meta":{"io.modelcontextprotocol/subscriptionId":request.body["id"]}
            }});
            sse(socket);
            chunk(socket, &format!("id: unused\ndata: {ack}\n\n"));
        };
        let mut listen = None;
        for _ in 0..2 {
            let (request, socket) = accept(&listener);
            match request.body["method"].as_str() {
                Some("subscriptions/listen") => listen = Some((request, socket)),
                Some("tools/list") => list_reply(socket, &request, "initial"),
                method => panic!("unexpected method {method:?}"),
            }
        }
        let (first, mut stream) = listen.unwrap();
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        acknowledge(&first, &mut stream);
        let (list, socket) = accept(&listener);
        list_reply(socket, &list, "before_disconnect");
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(stream);
        let (reopened, mut stream) = accept(&listener);
        assert_ne!(first.body["id"], reopened.body["id"]);
        acknowledge(&reopened, &mut stream);
        chunk(
            &mut stream,
            &format!(
                "data: {}\n\n",
                rpc(&reopened.body["id"], json!({"resultType":"complete"}))
            ),
        );
        stream.write_all(b"0\r\n\r\n").unwrap();
        drop(stream);
        let (list, socket) = accept(&listener);
        list_reply(socket, &list, "after_reconnect");
    });
    let config =
        json!({"mcpServers":{"remote":{"type":"http","url":format!("http://{address}/mcp")}}})
            .to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_noa-code"))
        .env_remove("NOA_RESULT")
        .env_remove("NOA_BIN")
        .env_remove("MCP_SDK_GENERATION")
        .env("MCP_PROTOCOL_NEGOTIATION", "auto")
        .env("CLAUDE_CONFIG_DIR", "/dev/null")
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--setting-sources=",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (send, events) = mpsc::channel();
    let output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if send
                .send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let mut input = child.stdin.take().unwrap();
    let init =
        json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}});
    writeln!(input, "{init}").unwrap();
    let next = || events.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(next()["response"]["subtype"], "success");
    let mut wait_for_tool = |name: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        loop {
            let request = json!({"type":"control_request","request_id":"status","request":{"subtype":"mcp_status"}});
            writeln!(input, "{request}").unwrap();
            let event = next();
            let server = &event["response"]["response"]["mcpServers"][0];
            assert_eq!(server["status"], "connected", "{event}");
            if server["tools"][0]["name"] == name {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "{event}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    wait_for_tool("mcp__remote__initial");
    for name in [
        "mcp__remote__before_disconnect",
        "mcp__remote__after_reconnect",
    ] {
        release.send(()).unwrap();
        wait_for_tool(name);
    }
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
    server.join().unwrap();
}

#[test]
fn streamable_http_delivers_url_completion_from_get_while_the_sdk_is_idle() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let serve = listener.try_clone().unwrap();
    let (release, ready) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (request, socket) = accept(&serve);
        assert_eq!(request.body["method"], "initialize");
        respond(
            socket,
            "200 OK",
            "Content-Type: application/json\r\nMCP-Session-Id: fixture-session\r\n",
            &rpc(&request.body["id"], initialize("2025-11-25")),
        );
        let (request, socket) = accept(&serve);
        assert_eq!(request.body["method"], "notifications/initialized");
        respond(socket, "202 Accepted", "", "");
        let mut events = None;
        let mut reply = None;
        let mut consent = false;
        while events.is_none() || reply.is_none() || !consent {
            let (request, mut socket) = accept(&serve);
            assert_eq!(request.headers["mcp-session-id"], "fixture-session");
            assert_eq!(request.headers["mcp-protocol-version"], "2025-11-25");
            match (request.method.as_str(), request.body["method"].as_str()) {
                ("GET", _) => {
                    assert_eq!(request.headers["accept"], "text/event-stream");
                    sse(&mut socket);
                    chunk(&mut socket, ": ready\n\n");
                    events = Some(socket);
                }
                ("POST", Some("tools/list")) => {
                    respond(
                        socket,
                        "200 OK",
                        "Content-Type: application/json\r\n",
                        &rpc(&request.body["id"], tools()),
                    );
                }
                ("POST", Some("tools/call")) => {
                    sse(&mut socket);
                    let question = json!({
                        "jsonrpc":"2.0","id":"elicitation","method":"elicitation/create","params":{
                            "mode":"url","message":"Connect a workspace.",
                            "url":"https://example.test/connect","elicitationId":"approved"
                        }
                    });
                    chunk(&mut socket, &format!("data: {question}\n\n"));
                    reply = Some((socket, request.body["id"].clone()));
                }
                ("POST", None) => {
                    assert_eq!(
                        request.body,
                        json!({"jsonrpc":"2.0","id":"elicitation","result":{"action":"accept"}})
                    );
                    respond(socket, "202 Accepted", "", "");
                    consent = true;
                }
                _ => panic!("unexpected request: {} {}", request.method, request.body),
            }
        }
        let (mut reply, id) = reply.unwrap();
        chunk(
            &mut reply,
            &format!(
                "data: {}\n\n",
                rpc(&id, json!({"content":[{"type":"text","text":"connected"}]}))
            ),
        );
        reply.write_all(b"0\r\n\r\n").unwrap();

        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        let done = json!({"jsonrpc":"2.0","method":"notifications/elicitation/complete","params":{"elicitationId":"approved"}});
        chunk(&mut events.unwrap(), &format!("data: {done}\n\n"));
    });

    let config = json!({"mcpServers":{"remote":{
        "type":"http","url":format!("http://{}/mcp", listener.local_addr().unwrap())
    }}})
    .to_string();
    let mut child = Command::new(env!("CARGO_BIN_EXE_noa-code"))
        .env_remove("NOA_RESULT")
        .env_remove("NOA_BIN")
        .env("CLAUDE_CONFIG_DIR", "/dev/null")
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .current_dir(std::env::temp_dir())
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--setting-sources=",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__remote__remote_lookup",
            "--model",
            "sonnet",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let (send, events) = mpsc::channel();
    let output = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            if send
                .send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let mut send = |value: Value| {
        writeln!(input, "{value}").unwrap();
        input.flush().unwrap();
    };
    let next = || events.recv_timeout(Duration::from_secs(10)).unwrap();
    send(json!({"type":"control_request","request_id":"init","request":{"subtype":"initialize"}}));
    assert_eq!(next()["response"]["subtype"], "success");
    send(
        json!({"type":"control_request","request_id":"call","request":{
            "subtype":"mcp_call","tool":"mcp__remote__remote_lookup","arguments":{}
        }}),
    );
    let elicitation = next();
    assert_eq!(elicitation["request"]["subtype"], "elicitation");
    send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":elicitation["request_id"],"response":{"action":"accept"}
    }}));
    let response = next();
    assert_eq!(response["response"]["request_id"], "call");
    assert_eq!(
        response["response"]["response"]["content"][0]["text"],
        "connected"
    );
    release.send(()).unwrap();
    let completed = next();
    assert_eq!(completed["subtype"], "elicitation_complete");
    assert_eq!(completed["mcp_server_name"], "remote");
    assert_eq!(completed["elicitation_id"], "approved");
    drop(input);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
    server.join().unwrap();
}
