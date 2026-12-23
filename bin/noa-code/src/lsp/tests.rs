use super::*;
use noa_code_agent::{Agent, Observer, Retry};
use noa_code_core::{
    Block, ModelClient, ModelError, Request, Response, StopReason, Tool, ToolContext, ToolOutput,
    async_trait,
};
use noa_code_tools::{
    LocalPlugin, PermissionMode, PermissionRules, default_tools_with_file_feedback,
};
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;

const SERVER: &str = r#"
import json
import os
import sys

def receive():
    header = sys.stdin.buffer.readline()
    if not header:
        return None
    assert header.startswith(b"Content-Length: ")
    length = int(header.split(b":", 1)[1])
    assert sys.stdin.buffer.readline() == b"\r\n"
    return json.loads(sys.stdin.buffer.read(length))

def send(message):
    body = json.dumps({"jsonrpc":"2.0", **message}).encode()
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()

def reply(request, result):
    send({"id": request["id"], "result": result})

initial = receive()
assert initial["method"] == "initialize"
assert initial["params"]["rootUri"].endswith("/workspace")
assert initial["params"]["initializationOptions"] == {"read": True}
reply(initial, {"capabilities":{"textDocumentSync":{"change":2}}})
assert receive()["method"] == "initialized"
assert receive()["params"]["settings"] == {"feature":{"enabled":True}}
send({"id":"configuration","method":"workspace/configuration","params":{"items":[{"section":"feature.enabled"}]}})
uri = None
source = None
while (message := receive()) is not None:
    if message.get("id") == "configuration":
        assert message["result"] == [True]
        continue
    method = message["method"]
    params = message.get("params")
    if method == "textDocument/didOpen":
        doc = params["textDocument"]
        uri, source = doc["uri"], doc["text"]
        assert doc["languageId"] == "rust"
    elif method == "textDocument/didChange":
        change = params["contentChanges"][0]
        assert change["range"]["start"] == {"line":0,"character":0}
        if source == "a🚀":
            assert change["range"]["end"] == {"line":0,"character":3}
        source = change["text"]
    elif method == "textDocument/hover":
        assert params["position"] == {"line":0,"character":1}
        reply(message, {"contents":{"kind":"plaintext","value":source}, "fixturePid":os.getpid()})
    elif method == "textDocument/references":
        assert params["context"]["includeDeclaration"]
        reply(message, [{"uri":uri},{"uri":uri.replace("test.rs","restricted.rs")}])
    elif method == "textDocument/prepareCallHierarchy":
        reply(message, [{"name":"fixture","uri":uri}])
    elif method == "callHierarchy/outgoingCalls":
        reply(message, [{"to":params["item"],"fromRanges":[]}])
    elif method == "textDocument/implementation":
        sys.exit(9)
    elif method == "shutdown":
        reply(message, None)
    elif method == "exit":
        break
    else:
        raise ValueError(method)
"#;

#[tokio::test]
async fn language_tool_syncs_files_routes_requests_and_restarts_a_crashed_server() {
    let area = noa_code_tools::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let cwd = root.join("workspace");
    let plugin = root.join("plugin");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    fs::create_dir(plugin.join("extra")).unwrap();
    fs::write(plugin.join("server.py"), SERVER).unwrap();
    fs::write(cwd.join("test.rs"), "a🚀").unwrap();
    fs::write(cwd.join("restricted.rs"), "protected").unwrap();
    fs::write(
        plugin.join(".lsp.json"),
        json!({
            "test":{"command":"unused","extensionToLanguage":{".rs":"rust"}}
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({
            "name":"fixture","lspServers":["./extra/servers.json"]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        plugin.join("extra/servers.json"),
        json!({
            "test":{
                "command":"python3","args":["${CLAUDE_PLUGIN_ROOT}/server.py"],
                "extensionToLanguage":{".rs":"rust"},"maxRestarts":1,
                "startupTimeout":4000,"requestTimeout":4000,"shutdownTimeout":1000,
                "initializationOptions":{"read":true},"settings":{"feature":{"enabled":true}}
            }
        })
        .to_string(),
    )
    .unwrap();
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            &cwd,
            &cwd,
            false,
            json!({"permissions":{"deny":["Read(restricted.rs)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let (plugins, errors) = LocalPlugin::discover(&[plugin], &rules, |_, _| true);
    assert!(errors.is_empty(), "{errors:?}");
    let servers = Servers::default();
    let tool = LanguageTool::new(servers.clone(), Arc::new(rules), Arc::default());
    assert!(!tool.available());
    assert_eq!(servers.replace_plugins(&plugins, &cwd).await, (1, vec![]));
    assert!(tool.available());
    let cx = ToolContext { cwd: cwd.clone() };
    let query =
        |operation| json!({"operation":operation,"filePath":"test.rs","line":1,"character":2});
    let decode = |out: ToolOutput| {
        assert!(!out.is_error, "{}", out.content);
        serde_json::from_str::<Value>(&out.content).unwrap()
    };
    let first = decode(tool.run(query("hover"), &cx).await);
    assert_eq!(first["contents"]["value"], "a🚀");
    fs::write(cwd.join("test.rs"), "updated").unwrap();
    assert_eq!(servers.replace_plugins(&plugins, &cwd).await, (1, vec![]));
    let second = decode(tool.run(query("hover"), &cx).await);
    assert_eq!(second["contents"]["value"], "updated");
    assert_eq!(second["fixturePid"], first["fixturePid"]);
    let references = decode(tool.run(query("findReferences"), &cx).await);
    assert_eq!(references.as_array().unwrap().len(), 1);
    let outgoing = decode(tool.run(query("outgoingCalls"), &cx).await);
    assert_eq!(outgoing[0]["to"]["name"], "fixture");
    assert!(tool.run(query("goToImplementation"), &cx).await.is_error);
    let restarted = decode(tool.run(query("hover"), &cx).await);
    assert_ne!(restarted["fixturePid"], first["fixturePid"]);
    assert_eq!(servers.replace_plugins(&[], &cwd).await, (0, vec![]));
    assert!(!tool.available());
}

#[tokio::test]
async fn file_edits_send_only_new_diagnostics_from_readable_files_to_the_model() {
    struct Model(Vec<Block>);

    #[async_trait]
    impl ModelClient for Model {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            let first = request.messages.len() == 1;
            if !first {
                let results = &request.messages.last().unwrap().blocks;
                assert!(results.iter().any(|block| matches!(
                        block,
                        Block::ToolResult { content, .. }
                            if content.contains("new warning") && content.contains("dependent type error")
                    )));
            }
            Ok(Response {
                blocks: if first {
                    self.0.clone()
                } else {
                    vec![Block::Text("Done".into())]
                },
                stop: if first {
                    StopReason::ToolUse
                } else {
                    StopReason::EndTurn
                },
                cached_input_tokens: None,
            })
        }
    }

    #[derive(Default)]
    struct Notices(Vec<String>);

    impl Observer for Notices {
        fn on_text(&mut self, _: &str) {}
        fn on_tool_call(&mut self, _: &str, _: &Value) {}
        fn on_tool_result(&mut self, _: &str, output: &ToolOutput) {
            if let Some(diagnostics) = &output.diagnostics {
                self.0.push(diagnostics.summary.clone());
            }
        }
    }

    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    let outside = noa_code_tools::tempdir().unwrap();
    let outside_file = outside.path().canonicalize().unwrap().join("outside.diag");
    fs::write(&outside_file, "external").unwrap();
    std::os::unix::fs::symlink(&outside_file, cwd.join("link.diag")).unwrap();
    let plugin = cwd.join("plugin");
    fs::create_dir(&plugin).unwrap();
    fs::write(cwd.join("edit.diag"), "old").unwrap();
    for file in ["related.diag", "transient.diag", "restricted.diag"] {
        fs::write(cwd.join(file), "existing").unwrap();
    }
    fs::write(
            plugin.join("server.py"),
            r#"
import json
import os
from pathlib import Path
import sys
import time

def receive():
    head = sys.stdin.buffer.readline()
    if head:
        assert sys.stdin.buffer.readline() == b"\r\n"
        return json.loads(sys.stdin.buffer.read(int(head.split(b":")[1])))

def frame(**message):
    body = json.dumps({"jsonrpc":"2.0", **message}).encode()
    return b"Content-Length: %d\r\n\r\n" % len(body) + body

def send(data):
    sys.stdout.buffer.write(data)
    sys.stdout.buffer.flush()

def issue(message, line, severity):
    return {"message": message, "severity": severity,
            "range": {"start":{"line":line, "character":2}, "end":{"line":line, "character":3}}}

def report(uri, version, issues):
    params = {"uri":uri, "diagnostics":issues}
    if version is not None:
        params["version"] = version
    return frame(method="textDocument/publishDiagnostics", params=params)

def uri_for(name):
    return (Path.cwd() / name).as_uri()

old_related = [issue("preexisting dependent error", 4, 1)]

initial = receive()
assert initial["params"]["capabilities"]["textDocument"]["publishDiagnostics"]["versionSupport"]
send(frame(id=initial["id"], result={"capabilities":{"textDocumentSync":{"change":1,
           "save":{"includeText":True}}}}))
assert receive()["method"] == "initialized"
pending = b""
while (message := receive()) is not None:
    if pending:
        send(pending)
        pending = b""
    method, params = message["method"], message.get("params")
    if method in ("textDocument/didOpen", "textDocument/didChange"):
        doc = params["textDocument"]
        uri, version = doc["uri"], doc["version"]
        assert uri.endswith(("edit.diag", "partial.diag", "indirect.diag")), uri
        source = doc["text"] if method.endswith("didOpen") else params["contentChanges"][0]["text"]
        if source == "old" and method.endswith("didOpen"):
            send(report(uri, version, [issue("preexisting error", 0, 1)]))
            send(report(uri_for("related.diag"), version, old_related))
    elif method == "textDocument/didSave":
        assert params["text"] == source and params["textDocument"]["uri"] == uri
        issues = [issue("preexisting error", 0, 1)] if "old" in source else []
        if "warn" in source:
            issues.append(issue("new warning", source.splitlines().index("warn"), 2))
            issues.append(issue("hint", 0, 4))
        if uri.endswith("partial.diag"):
            data = report(uri, version, [issue("late", 0, 1)])
            cut = data.index(b"\r\n\r\n") + 7
            send(data[:cut])
            pending = data[cut:]
        elif uri.endswith("indirect.diag"):
            send(report(uri_for("related.diag"), None, [issue("cross-file-only warning", 2, 2)]))
        else:
            send(report(uri + ".other", version, [issue("unrelated", 0, 1)]))
            send(report(uri, version - 2, [issue("obsolete", 0, 1)]))
            send(report(uri, version, issues))
            time.sleep(0.025)
            related = old_related + ([issue("dependent type error", 5, 1)] if "warn" in source else [])
            send(report(uri_for("related.diag"), version, related))
            send(report(uri_for("related.diag"), version - 1, [issue("stale dependent issue", 0, 1)]))
            send(report(uri_for("transient.diag"), None, [issue("temporary issue", 0, 2)]))
            send(report(uri_for("transient.diag"), None, []))
            send(report(uri_for("restricted.diag"), None, [issue("denied diagnosis", 0, 1)]))
            send(report(uri_for("link.diag"), None, [issue("symlink diagnosis", 0, 1)]))
            send(report(Path(os.environ["FIXTURE_OUTSIDE"]).as_uri(), None, [issue("outside diagnosis", 0, 1)]))
    elif method == "textDocument/hover":
        send(frame(id=message["id"], result={"contents":"same connection after timeout"}))
    elif method == "shutdown":
        send(frame(id=message["id"], result=None))
    elif method == "exit":
        break
    else:
        raise ValueError(method)
"#,
        )
        .unwrap();
    let config = json!({
        "command":"python3","args":["${CLAUDE_PLUGIN_ROOT}/server.py"],
        "env":{"FIXTURE_OUTSIDE":outside_file},
        "extensionToLanguage":{".diag":"fixture"},"requestTimeout":1200,"maxRestarts":0
    });
    let mut disabled = config.clone();
    disabled["diagnostics"] = json!(false);
    disabled["extensionToLanguage"] = json!({".disabled":"fixture"});
    fs::write(
        plugin.join(".lsp.json"),
        json!({"enabled":config,"disabled":disabled}).to_string(),
    )
    .unwrap();
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            &cwd,
            &cwd,
            false,
            json!({"permissions":{"deny":["Read(restricted.diag)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let rules = Arc::new(rules);
    let (plugins, errors) = LocalPlugin::discover(&[plugin], &rules, |_, _| true);
    assert!(errors.is_empty(), "{errors:?}");
    let servers = Servers::default();
    assert_eq!(servers.replace_plugins(&plugins, &cwd).await, (2, vec![]));
    let lsp = LanguageTool::new(servers.clone(), rules.clone(), Arc::default());
    let (mut tools, _) = default_tools_with_file_feedback(
        PermissionMode::Full,
        |_| true,
        Default::default(),
        rules,
        None,
        Some(Arc::new(lsp.clone())),
    );
    tools.push(Box::new(lsp));
    let calls = [
        ("write", json!({"path":"edit.diag","content":"old\nwarn"})),
        (
            "edit",
            json!({"path":"edit.diag","old":"old","new":"\nold"}),
        ),
        ("edit", json!({"path":"edit.diag","old":"\nwarn","new":""})),
        (
            "edit",
            json!({"path":"edit.diag","old":"old","new":"old\nwarn"}),
        ),
        (
            "edit",
            json!({"path":"edit.diag","old":"absent","new":"unexpected"}),
        ),
        (
            "write",
            json!({"path":"indirect.diag","content":"indirect"}),
        ),
        ("write", json!({"path":"restricted.diag","content":"warn"})),
        ("write", json!({"path":"quiet.disabled","content":"warn"})),
        ("write", json!({"path":"partial.diag","content":"partial"})),
        (
            "LSP",
            json!({"operation":"hover","filePath":"partial.diag","line":1,"character":1}),
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, input))| Block::ToolCall {
        id: format!("call_{i}"),
        name: name.into(),
        input,
    })
    .collect();
    let agent = Agent {
        client: Box::new(Model(calls)),
        fallback: None,
        tools,
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: ToolContext { cwd: cwd.clone() },
        additional_directories: Vec::new(),
        max_turns: 3,
        retry: Retry::new(|_| Box::pin(async {})),
    };
    let mut notices = Notices::default();
    let outcome = agent.run("make fixture edits", &mut notices).await.unwrap();
    let results = outcome
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ToolResult {
                content, is_error, ..
            } => Some((content.as_str(), *is_error)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 10);
    for (i, (content, is_error)) in results.iter().enumerate() {
        assert_eq!(*is_error, matches!(i, 4 | 6), "{i}: {content}");
        assert_eq!(
            content.contains("<diagnostics>"),
            matches!(i, 0 | 3 | 5),
            "{content}"
        );
    }
    assert!(results[0].0.contains("2:3 warning \"new warning\""));
    assert!(results[3].0.contains("3:3 warning \"new warning\""));
    for i in [0, 3] {
        assert!(
            results[i]
                .0
                .contains("related.diag\n  6:3 error \"dependent type error\"")
        );
    }
    assert!(
        results[5]
            .0
            .contains("related.diag\n  3:3 warning \"cross-file-only warning\"")
    );
    for (content, _) in &results {
        for hidden in [
            "preexisting error",
            "preexisting dependent error",
            "hint",
            "unrelated",
            "obsolete",
            "stale dependent issue",
            "temporary issue",
            "denied diagnosis",
            "symlink diagnosis",
            "outside diagnosis",
        ] {
            assert!(!content.contains(hidden), "{content}");
        }
    }
    assert!(results[9].0.contains("same connection after timeout"));
    assert_eq!(
        notices.0,
        [
            "Found 2 new diagnostic issues in 2 files",
            "Found 2 new diagnostic issues in 2 files",
            "Found 1 new diagnostic issue in 1 file",
        ]
    );
    assert_eq!(
        fs::read_to_string(cwd.join("edit.diag")).unwrap(),
        "\nold\nwarn"
    );
    assert_eq!(servers.replace_plugins(&[], &cwd).await, (0, vec![]));
}
