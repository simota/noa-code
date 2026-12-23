use crate::support::cli::noa_code_command;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

pub(crate) fn mcp_stdio_request(
    stream: &mut PrintStream,
    id: Value,
    method: &str,
    params: Value,
) -> Value {
    stream.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
    let reply = stream.event();
    assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
    assert_eq!(reply["id"], id, "{reply}");
    reply
}

pub(crate) fn mcp_stdio_initialized_command(
    workspace: &Workspace,
    protocol: &str,
    flags: &[&str],
    gateway: Option<&FakeAnthropic>,
) -> PrintStream {
    let process = noa_code_command(gateway, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .args(["mcp", "serve", "--debug", "--verbose"])
        .args(flags)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = PrintStream::attach(process);
    let result = mcp_stdio_request(
        &mut stream,
        json!("initialize"),
        "initialize",
        json!({"protocolVersion":protocol,"capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}),
    );
    assert_eq!(result["result"]["serverInfo"]["name"], "noa-code");
    assert_eq!(result["result"]["capabilities"]["tools"], json!({}));
    assert_eq!(
        result["result"]["protocolVersion"],
        if protocol == "2026-07-28" {
            "2025-11-25"
        } else {
            protocol
        }
    );
    stream.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    stream
}

pub(crate) const MCP_STDIO_FIXTURE: &str = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"Fixture","version":"1"}}' ;;
        *'"method":"tools/list"'*) result='{"tools":[{"name":"lookup","description":"Look up a fixture","inputSchema":{"type":"object","properties":{"query":{"type":"string"}}}}]}' ;;
        *'"method":"tools/call"'*) result='{"content":[{"type":"text","text":"fixture lookup result"}]}' ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

pub(crate) const MCP_PROMPT_FIXTURE: &str = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"prompts":{}},"serverInfo":{"name":"Fixture","version":"1"}}' ;;
        *'"method":"prompts/list"'*'"cursor":"next"'*) result='{"prompts":[{"name":"check.docs","description":"Check documentation","arguments":[{"name":"file","required":true},{"name":"focus"}]}]}' ;;
        *'"method":"prompts/list"'*) result='{"prompts":[],"nextCursor":"next"}' ;;
        *'"method":"prompts/get"'*'"arguments":{"file":"guide.md","focus":"links"},"name":"check.docs"'*) result='{"messages":[{"role":"user","content":{"type":"text","text":"Check guide.md for broken links."}},{"role":"user","content":{"type":"resource","resource":{"uri":"doc://guide","mimeType":"text/plain","text":"Example reference."}}}]}' ;;
        *'"method":"prompts/get"'*) result='{}' ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

pub(crate) const MCP_RESOURCE_FIXTURE: &str = r#"
while IFS= read -r request; do
    case "$request" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-11-25","capabilities":{"resources":{}},"serverInfo":{"name":"Fixture","version":"1"}}' ;;
        *'"method":"resources/list"'*'"cursor":"next"'*) result='{"resources":[{"uri":"docs://guide","name":"Guide","mimeType":"text/plain"}]}' ;;
        *'"method":"resources/list"'*) result='{"resources":[{"uri":"ui://page","name":"UI"}],"nextCursor":"next"}' ;;
        *'"method":"resources/read"'*'"uri":"docs://guide"'*) result='{"contents":[{"uri":"docs://guide","text":"Guide contents."}]}' ;;
        *'"method":"resources/read"'*) result='{"contents":[]}' ;;
        *) continue ;;
    esac
    id=${request#*\"id\":}
    id=${id%%,*}
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;
