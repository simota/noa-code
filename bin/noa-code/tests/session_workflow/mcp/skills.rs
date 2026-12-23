use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn terminal_mcp_skills_list_and_load_only_verified_entry_points() {
    let workspace = Workspace::new();
    let script = workspace.path("skills.py");
    let requests = workspace.path("skill-requests");
    std::fs::write(&script, r#"
import hashlib
import json
import sys

def content(name):
    return f"---\nname: {name}\ndescription: Fixture {name}\nlicense: MIT\n---\nUse the published workflow for {name}.\n"

def manifest(name):
    uri = f"skill://{name}/SKILL.md"
    data = content(name).encode()
    files = [{"uri":uri,"digest":"sha256:"+hashlib.sha256(data).hexdigest(),"size":len(data)}]
    return {"uri":uri,"frontmatter":{"name":name,"description":f"Fixture {name}",
             "license":"Apache-2.0" if name == "metadata" else "MIT"},
            "resources":"dynamic" if name == "dynamic" else files}

lookups = {}
for frame in sys.stdin:
    message = json.loads(frame)
    method = message["method"]
    fields = message.get("params", {})
    uri = fields.get("uri", "")
    name = uri.removeprefix("skill://").removesuffix("/SKILL.md")
    with open(sys.argv[1], "a") as log:
        print(method, uri, file=log)
    assert fields["_meta"]["io.modelcontextprotocol/protocolVersion"] == "2026-07-28"
    result = {"resultType":"complete","ttlMs":0,"cacheScope":"private"}
    if method == "server/discover":
        result.update(supportedVersions=["2026-07-28"], capabilities={
            "resources":{},"extensions":{"io.modelcontextprotocol/skills":{}}})
    elif method == "resources/list":
        result["resources"] = []
    elif method == "skills/list":
        if fields.get("cursor") == "second":
            result["skills"] = [manifest(name) for name in ("tampered","blocked","dynamic","metadata")]
        else:
            result.update(skills=[manifest("guide"),manifest("changed")], nextCursor="second")
    elif method == "skills/get":
        result["skill"] = manifest("guide" if name == "swapped" else name)
        lookups[name] = lookups.get(name, 0) + 1
        if name == "hidden":
            result["skill"]["frontmatter"]["user-invocable"] = False
        if name == "changed" or (name == "racing" and lookups[name] == 2):
            result["skill"]["resources"][0]["digest"] = "sha256:"+"a"*64
    elif method == "resources/read":
        body = content(name)
        if name == "tampered":
            body = body.replace("published", "rewritten")
        result["contents"] = [{"uri":uri,"text":body}]
    else:
        raise RuntimeError(method)
    print(json.dumps({"jsonrpc":"2.0","id":message["id"],"result":result}), flush=True)
    "#).unwrap();
    let gateway = FakeAnthropic::answering(&["Workflow received.", "Unlisted workflow received."]);
    let config =
        json!({"mcpServers":{"docs":{"command":"python3","args":[script,requests]}}}).to_string();
    let mut command = noa_code_command(Some(&gateway), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("MCP_PROTOCOL_NEGOTIATION", "auto")
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env("MCP_DISCOVERY_CACHE", "0");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "repl",
            "--plain",
            "--trust-project-instructions",
            "--mcp-config",
            &config,
            "--strict-mcp-config",
            "--settings",
            r#"{"permissions":{"deny":["Skill(docs:blocked)","Skill(docs:unlisted-blocked)"]}}"#,
        ],
        &[
            ("Trust this workspace? [y/N] ", "y\n"),
            ("noa-code> ", "/skills\n"),
            ("noa-code> ", "/docs:changed quarterly.xml\n"),
            ("noa-code> ", "/docs:tampered quarterly.xml\n"),
            ("noa-code> ", "/docs:metadata quarterly.xml\n"),
            ("noa-code> ", "/docs:blocked quarterly.xml\n"),
            ("noa-code> ", "/docs:guide quarterly.xml\n"),
            ("noa-code> ", "/docs:skill://unlisted-blocked/SKILL.md\n"),
            ("noa-code> ", "/docs:skill://swapped/SKILL.md\n"),
            ("noa-code> ", "/docs:skill://hidden/SKILL.md\n"),
            ("noa-code> ", "/docs:skill://racing/SKILL.md\n"),
            ("noa-code> ", "/docs:skill://unlisted/SKILL.md annual.xml\n"),
            ("noa-code> ", "/skills\n"),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let (stdout, stderr) = text(&output);
    let screen = format!("{stdout}\n{stderr}");
    assert!(screen.contains("docs:guide  Fixture guide"), "{screen}");
    assert!(
        screen.contains("docs:tampered  Fixture tampered"),
        "{screen}"
    );
    assert!(
        !screen.contains("Fixture blocked") && !screen.contains("Fixture dynamic"),
        "{screen}"
    );
    assert!(!screen.contains("Fixture unlisted"), "{screen}");
    assert!(
        screen.contains("MCP skill changed since discovery"),
        "{screen}"
    );
    assert!(
        screen.contains("MCP skill content does not match its published digest"),
        "{screen}"
    );
    assert!(
        screen.contains("MCP skill frontmatter differs from its published metadata"),
        "{screen}"
    );
    assert!(
        screen.contains("MCP skill /docs:blocked is denied"),
        "{screen}"
    );
    let received = gateway.requests();
    assert_eq!(received.len(), 2);
    let messages = received[0]["messages"].to_string();
    assert!(messages.contains("Use the published workflow for guide."));
    assert!(messages.contains("Arguments: quarterly.xml"));
    assert!(!messages.contains("Use the rewritten workflow"));
    let messages = received[1]["messages"].to_string();
    assert!(messages.contains("Use the published workflow for unlisted."));
    assert!(messages.contains("Arguments: annual.xml"));
    let requests = std::fs::read_to_string(requests).unwrap();
    assert_eq!(
        requests
            .lines()
            .filter(|line| line.starts_with("skills/list"))
            .count(),
        2
    );
    assert!(requests.contains("skills/get skill://guide/SKILL.md"));
    assert!(requests.contains("resources/read skill://guide/SKILL.md"));
    assert!(!requests.contains("resources/read skill://changed/"));
    assert!(!requests.contains("skill://blocked/"));
    assert!(!requests.contains("skill://unlisted-blocked/"));
    assert!(requests.contains("skills/get skill://swapped/SKILL.md"));
    assert!(requests.contains("skills/get skill://hidden/SKILL.md"));
    assert!(!requests.contains("resources/read skill://hidden/"));
    assert!(!requests.contains("resources/read skill://swapped/"));
    assert_eq!(
        requests
            .matches("skills/get skill://racing/SKILL.md")
            .count(),
        2
    );
    assert!(!requests.contains("resources/read skill://racing/"));
    assert_eq!(requests.matches("resources/read skill://guide/").count(), 1);
    assert!(requests.contains("skills/get skill://unlisted/SKILL.md"));
    assert!(requests.contains("resources/read skill://unlisted/SKILL.md"));
}

#[test]
fn terminal_mcp_skill_support_files_are_verified_on_resource_reads() {
    let workspace = Workspace::new();
    let script = workspace.path("support-files.py");
    let requests = workspace.path("skill-requests");
    let transcript = workspace.path("skill-session.jsonl");
    std::fs::write(
        &script,
        r#"
import base64
import hashlib
import json
from pathlib import Path
import sys

server, log = sys.argv[1:]
root = "skill://guide"
entry = root + "/SKILL.md"
body = "---\nname: guide\ndescription: Fixture guide\n---\nRead references/guide.txt.\n"
files = {entry: body.encode(), root+"/references/guide.txt": b"Verified reference",
         root+"/changed.txt": b"Original", root+"/short.txt": b"Original",
         root+"/redirect.txt": b"Original", root+"/duplicate.txt": b"Original",
         root+"/filler.txt": b"Original", root+"/asset.bin": b"\x00\xff\x80\xfe",
         root+"/bad.bin": b"\x00\xff\x80\xfe",
         root+"/large.txt": b"Large verified payload\n" + b"\x00" * (3 * 1024 * 1024) + b"\nLarge verified tail"}
if Path(log).with_name("new-skill-version").exists():
    files[root+"/references/guide.txt"] = b"Adjusted reference"
manifest = {"uri":entry,"frontmatter":{"name":"guide","description":"Fixture guide"},
            "resources":[{"uri":uri,"digest":"sha256:"+hashlib.sha256(data).hexdigest(),
                          "size":len(data)} for uri,data in files.items()]}

for frame in sys.stdin:
    message = json.loads(frame)
    method = message["method"]
    uri = message.get("params",{}).get("uri", "")
    with open(log, "a") as output:
        print(server, method, uri, file=output)
    result = {"resultType":"complete","ttlMs":0,"cacheScope":"private"}
    if method == "server/discover":
        extensions = {"io.modelcontextprotocol/skills":{}} if server == "docs" else {}
        result.update(supportedVersions=["2026-07-28"], capabilities={
            "resources":{},"extensions":extensions})
    elif method == "resources/list":
        result["resources"] = []
    elif method == "skills/list":
        result["skills"] = [manifest]
    elif method == "skills/get":
        result["skill"] = manifest
    elif method == "resources/read":
        if server == "other":
            contents = [{"uri":uri,"text":"Independent server resource"}]
        elif uri.endswith(("/asset.bin", "/bad.bin")):
            blob = base64.b64encode(files[uri]).decode() if uri.endswith("/asset.bin") else "AP+A/h=="
            contents = [{"uri":uri,"blob":blob}]
        elif uri == "guide://package":
            contents = [{"uri":entry,"text":"Unsolicited skill replacement"}]
        else:
            text = files.get(uri, b"Unlisted ordinary resource").decode()
            if uri.endswith("/changed.txt"):
                text = "Modified"
            if uri.endswith("/short.txt"):
                text = "Short"
            if uri.endswith("/redirect.txt"):
                uri = root+"/filler.txt"
            contents = [{"uri":uri,"text":text}]
            if uri.endswith("/duplicate.txt"):
                contents *= 2
        result["contents"] = contents
    else:
        raise RuntimeError(method)
    print(json.dumps({"jsonrpc":"2.0","id":message["id"],"result":result}), flush=True)
"#,
    )
    .unwrap();
    let config = json!({"mcpServers":{
        "docs":{"command":"python3","args":[script,"docs",requests]},
        "other":{"command":"python3","args":[script,"other",requests]},
    }})
    .to_string();
    let read = |id, server, uri| {
        (
            id,
            "ReadMcpResourceTool",
            json!({"server":server,"uri":uri}),
        )
    };
    let gateway = FakeAnthropic::serving(vec![
        tool_batch([("list", "ListMcpResourcesTool", json!({"server":"docs"}))]),
        tool_batch([
            read("reference", "docs", "skill://guide/references/guide.txt"),
            read("changed", "docs", "skill://guide/changed.txt"),
            read("short", "docs", "skill://guide/short.txt"),
            read("redirect", "docs", "skill://guide/redirect.txt"),
            read("duplicate", "docs", "skill://guide/duplicate.txt"),
            read("binary", "docs", "skill://guide/asset.bin"),
            read("large", "docs", "skill://guide/large.txt"),
            read("bad_binary", "docs", "skill://guide/bad.bin"),
            read("unlisted", "docs", "skill://guide/unlisted.txt"),
            read("alias", "docs", "SKILL://%67uide/references/guide.txt"),
            read("package", "docs", "guide://package"),
            read("other", "other", "skill://guide/unlisted.txt"),
        ]),
        reply("Resources checked.", "end_turn"),
        reply("Attachment checked.", "end_turn"),
        reply("New conversation.", "end_turn"),
        tool_batch([read(
            "resumed",
            "docs",
            "skill://guide/references/guide.txt",
        )]),
        reply("Saved manifest checked.", "end_turn"),
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&gateway), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("MCP_PROTOCOL_NEGOTIATION", "auto")
            .env("MCP_CONNECTION_NONBLOCKING", "0")
            .env("MCP_DISCOVERY_CACHE", "0");
        command
    };
    let flags = [
        "repl",
        "--plain",
        "--trust-project-instructions",
        "--mcp-config",
        &config,
        "--strict-mcp-config",
        "--allowedTools=mcp__docs,mcp__other",
    ];
    let output = terminal_sequence_with_stdout(
        command(),
        &[&flags[..], &["--session", transcript.to_str().unwrap()]].concat(),
        &[
            ("Trust this workspace? [y/N] ", "y\n"),
            ("noa-code> ", "/docs:guide\n"),
            ("noa-code> ", "Check @docs:skill://guide/unlisted.txt\n"),
            ("noa-code> ", "/clear\n"),
            ("noa-code> ", "Read @docs:skill://guide/unlisted.txt\n"),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.context.mcp_skill_manifests.len(), 1);
    assert_eq!(saved.context.mcp_skill_manifests[0]["server"], "docs");
    std::fs::write(workspace.path("new-skill-version"), "").unwrap();
    let output = terminal_sequence_with_stdout(
        command(),
        &[&flags[..], &["--resume", transcript.to_str().unwrap()]].concat(),
        &[
            ("noa-code> ", "Read the reference again.\n"),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let received = gateway.requests();
    assert_eq!(received.len(), 7);
    assert!(
        received[0]["messages"]
            .to_string()
            .contains("Skill directory: skill://guide on MCP server docs")
    );
    let listed: Value = serde_json::from_str(
        received[1]["messages"][2]["content"][0]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(listed.as_array().unwrap().contains(&json!({"server":"docs","uri":"skill://guide/references/guide.txt","name":"references/guide.txt"})));
    let results = received[2]["messages"].to_string();
    let large = received[2]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap()
        .iter()
        .find(|block| block["tool_use_id"] == "large")
        .unwrap();
    assert!(large["is_error"] != true, "{large}");
    let large = large["content"].as_str().unwrap();
    assert!(
        large.starts_with("Large MCP result saved to ") && large.contains("Large verified payload")
    );
    let directory = noa_code_core::tool_results::for_transcript(&transcript);
    let stored = std::fs::read_dir(directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut expected = b"Large verified payload\n".to_vec();
    expected.extend(std::iter::repeat_n(0u8, 3 * 1024 * 1024));
    expected.extend_from_slice(b"\nLarge verified tail");
    assert_eq!(std::fs::read(stored).unwrap(), expected);
    for result in [
        "Verified reference",
        "AP+A/g==",
        "Independent server resource",
        "does not match its published digest or size",
        "returned a different file URI",
        "must return exactly one file",
        "invalid binary file",
        "absent from the held manifest",
        "must be read by their published URI",
    ] {
        assert!(results.contains(result), "Missing {result}: {results}");
    }
    for rejected in [
        "Modified",
        "Short",
        "Unsolicited skill replacement",
        "AP+A/h==",
    ] {
        assert!(
            !results.contains(rejected),
            "Unexpected {rejected}: {results}"
        );
    }
    let attachment = received[3]["messages"].to_string();
    assert!(
        attachment.contains("Cannot attach MCP resource"),
        "{attachment}"
    );
    assert!(
        !attachment.contains("Unlisted ordinary resource"),
        "{attachment}"
    );
    assert!(
        received[4]["messages"]
            .to_string()
            .contains("Unlisted ordinary resource")
    );
    let resumed = received[6]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(
        resumed.contains("does not match its published digest or size"),
        "{resumed}"
    );
    assert!(!resumed.contains("Adjusted reference"), "{resumed}");
    let requests = std::fs::read_to_string(requests).unwrap();
    assert!(!requests.contains("resources/read SKILL://"), "{requests}");
    assert_eq!(
        requests
            .matches("docs resources/read skill://guide/unlisted.txt")
            .count(),
        1,
        "{requests}"
    );
    assert_eq!(requests.matches("docs skills/get").count(), 1, "{requests}");
    let entry = requests
        .find("docs resources/read skill://guide/SKILL.md")
        .unwrap();
    let reference = requests
        .find("docs resources/read skill://guide/references/guide.txt")
        .unwrap();
    assert!(entry < reference, "{requests}");
}
