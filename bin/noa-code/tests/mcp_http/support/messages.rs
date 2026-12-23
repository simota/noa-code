use serde_json::{Value, json};
use std::net::TcpListener;
use std::process::Command;

pub(crate) fn rpc(id: &Value, result: Value) -> String {
    json!({"jsonrpc":"2.0","id":id,"result":result}).to_string()
}

pub(crate) fn initialize(protocol: &str) -> Value {
    json!({
        "protocolVersion":protocol,
        "capabilities":{"tools":{}},
        "serverInfo":{"name":"remote fixture","version":"1"}
    })
}

pub(crate) fn tools() -> Value {
    json!({"tools":[{"name":"remote_lookup","description":"Fixture tool","inputSchema":{"type":"object"}}]})
}

pub(crate) fn discover(listener: &TcpListener, transport: &str) {
    let workspace = std::env::temp_dir();
    let config = json!({"mcpServers":{"remote":{
        "type":transport,
        "url":format!("http://{}/mcp", listener.local_addr().unwrap()),
        "headers":{"X-Example":"fixture"}
    }}});
    let output = Command::new(env!("CARGO_BIN_EXE_noa-code"))
        .env_remove("NOA_RESULT")
        .env_remove("NOA_BIN")
        .env("CLAUDE_CONFIG_DIR", "/dev/null")
        .env("MCP_TIMEOUT", "5000")
        .current_dir(workspace)
        .args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--setting-sources=",
            "/mcp",
            "--strict-mcp-config",
            "--mcp-config",
            &config.to_string(),
            "--model",
            "sonnet",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        events[0]["mcp_servers"][0]["status"], "connected",
        "{events:?}"
    );
    assert_eq!(events[0]["tools"], json!(["mcp__remote__remote_lookup"]));
}
