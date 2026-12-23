use crate::support::messages::discover;
use crate::support::messages::initialize;
use crate::support::messages::rpc;
use crate::support::messages::tools;
use crate::support::server::accept;
use crate::support::server::chunk;
use crate::support::server::respond;
use std::io::Write;
use std::net::TcpListener;

#[test]
fn http_negotiation_falls_back_to_the_same_origin_legacy_sse_endpoint() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let serve = listener.try_clone().unwrap();
    let server = std::thread::spawn(move || {
        let (request, socket) = accept(&serve);
        assert_eq!(request.method, "POST");
        assert_eq!(request.body["method"], "initialize");
        respond(socket, "405 Method Not Allowed", "", "");
        let (request, mut stream) = accept(&serve);
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/mcp");
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
        chunk(&mut stream, "event: endpoint\ndata: /legacy/rpc\n\n");
        let (request, socket) = accept(&serve);
        assert_eq!(request.path, "/legacy/rpc");
        assert_eq!(request.headers["x-example"], "fixture");
        assert_eq!(request.body["method"], "initialize");
        respond(socket, "202 Accepted", "", "");
        chunk(
            &mut stream,
            &format!(
                "event: message\ndata: {}\n\n",
                rpc(&request.body["id"], initialize("2024-11-05"))
            ),
        );
        let (request, socket) = accept(&serve);
        assert_eq!(request.body["method"], "notifications/initialized");
        respond(socket, "202 Accepted", "", "");
        let (request, socket) = accept(&serve);
        assert_eq!(request.body["method"], "tools/list");
        respond(socket, "202 Accepted", "", "");
        chunk(
            &mut stream,
            &format!("data: {}\n\n", rpc(&request.body["id"], tools())),
        );
        stream.write_all(b"0\r\n\r\n").unwrap();
    });
    discover(&listener, "http");
    server.join().unwrap();
}
