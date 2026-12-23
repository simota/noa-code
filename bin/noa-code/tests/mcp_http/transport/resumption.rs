use crate::support::messages::discover;
use crate::support::messages::initialize;
use crate::support::messages::rpc;
use crate::support::messages::tools;
use crate::support::server::accept;
use crate::support::server::respond;
use std::net::TcpListener;

#[test]
fn streamable_http_resumes_the_response_without_posting_the_list_request_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let serve = listener.try_clone().unwrap();
    let server = std::thread::spawn(move || {
        let (request, socket) = accept(&serve);
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/mcp");
        assert_eq!(
            request.headers["accept"],
            "application/json, text/event-stream"
        );
        assert_eq!(request.headers["x-example"], "fixture");
        assert_eq!(request.body["method"], "initialize");
        assert!(!request.headers.contains_key("mcp-session-id"));
        respond(
            socket,
            "200 OK",
            "Content-Type: application/json\r\nMCP-Session-Id: fixture-session\r\n",
            &rpc(&request.body["id"], initialize("2025-11-25")),
        );
        let (request, socket) = accept(&serve);
        assert_eq!(request.headers["mcp-session-id"], "fixture-session");
        assert_eq!(request.headers["mcp-protocol-version"], "2025-11-25");
        assert_eq!(request.body["method"], "notifications/initialized");
        respond(socket, "202 Accepted", "", "");
        let (request, socket) = accept(&serve);
        assert_eq!(request.body["method"], "tools/list");
        respond(
            socket,
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            "id: first\r\nretry: 100\r\ndata:\r\n\r\n",
        );
        let (replay, socket) = accept(&serve);
        assert_eq!(replay.method, "GET");
        assert_eq!(replay.headers["last-event-id"], "first");
        assert_eq!(replay.headers["mcp-session-id"], "fixture-session");
        assert_eq!(replay.headers["accept"], "text/event-stream");
        respond(
            socket,
            "200 OK",
            "Content-Type: text/event-stream\r\n",
            &format!("data: {}\n\n", rpc(&request.body["id"], tools())),
        );
    });
    discover(&listener, "http");
    server.join().unwrap();
}
