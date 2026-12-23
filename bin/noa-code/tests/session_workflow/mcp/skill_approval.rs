use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn terminal_mcp_model_skills_require_approval_for_the_published_version() {
    check_terminal_mcp_skill_version_approval(false, false);
}

#[test]
fn terminal_mcp_model_skills_resolve_unlisted_uris_and_revoke_changed_approvals() {
    check_terminal_mcp_skill_version_approval(true, false);
}

#[test]
fn fullscreen_mcp_skill_click_remembers_the_published_version() {
    check_terminal_mcp_skill_version_approval(false, true);
}

const VERSIONED_SKILL_SERVER: &str = r#"
import hashlib
import json
import os
import sys

version = os.environ["NOA_TEST_SKILL_VERSION"]
files = {}
entries = {}
for name in ("guide", "blocked", "manual-only", "model-only"):
    uri = f"skill://{name}/SKILL.md"
    description = f"Fixture {name}"
    fields = {"name":name,"description":description}
    if name == "manual-only":
        fields["disable-model-invocation"] = True
    if name == "model-only":
        fields["user-invocable"] = False
    header = "\n".join(key+": "+str(value).lower() if isinstance(value, bool) else key+": "+value for key,value in fields.items())
    body = f"---\n{header}\n---\nFixture workflow {name} version {version}.\n"
    files[uri] = body
    entries[uri] = {"uri":uri,"frontmatter":fields,"resources":[{
        "uri":uri,"size":len(body.encode()),"digest":"sha256:"+hashlib.sha256(body.encode()).hexdigest()}]}

for frame in sys.stdin:
    message = json.loads(frame)
    method = message["method"]
    uri = message.get("params",{}).get("uri")
    result = {"resultType":"complete","ttlMs":0,"cacheScope":"private"}
    if method == "server/discover":
        result.update(supportedVersions=["2026-07-28"], capabilities={
            "resources":{},"extensions":{"io.modelcontextprotocol/skills":{}}})
    elif method == "resources/list":
        result["resources"] = []
    elif method == "skills/list":
        result["skills"] = [] if sys.argv[2] == "uri" else list(entries.values())
    elif method == "skills/get":
        result["skill"] = entries[uri]
    elif method == "resources/read":
        with open(sys.argv[1], "a") as log:
            print(version, uri, file=log)
        result["contents"] = [{"uri":uri,"text":files[uri]}]
    else:
        raise RuntimeError(method)
    print(json.dumps({"jsonrpc":"2.0","id":message["id"],"result":result}), flush=True)
"#;

fn check_terminal_mcp_skill_version_approval(by_uri: bool, click: bool) {
    let workspace = Workspace::new();
    let script = workspace.path("model-skills.py");
    let log = workspace.path("model-skill-reads");
    let user_settings = workspace.path("config/settings.json");
    let transcript = workspace.path("model-skills.jsonl");
    std::fs::write(&script, VERSIONED_SKILL_SERVER).unwrap();
    let lookup = if by_uri { "uri" } else { "listed" };
    let config =
        json!({"mcpServers":{"docs":{"command":"python3","args":[script,log,lookup]}}}).to_string();
    let reference = |name| {
        if by_uri {
            format!("docs:skill://{name}/SKILL.md")
        } else {
            format!("docs:{name}")
        }
    };
    let invoke = |id, name| {
        tool_batch([(
            id,
            "Skill",
            json!({"skill":reference(name),"args":"quarterly.txt"}),
        )])
    };
    let gateway = FakeAnthropic::serving(vec![
        invoke("first", "guide"),
        reply("First loaded.", "end_turn"),
        invoke("same", "guide"),
        reply("Same version loaded.", "end_turn"),
        invoke("blocked", "blocked"),
        reply("Denied rule checked.", "end_turn"),
        invoke("manual_only", "manual-only"),
        reply("Invocation flag checked.", "end_turn"),
        invoke("updated", "guide"),
        reply("New version loaded.", "end_turn"),
        invoke("always_ask", "model-only"),
        reply("Ask rule checked.", "end_turn"),
    ]);
    let command = |revision| {
        let mut command = noa_code_command(Some(&gateway), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("MCP_PROTOCOL_NEGOTIATION", "auto")
            .env("MCP_CONNECTION_NONBLOCKING", "0")
            .env("MCP_DISCOVERY_CACHE", "0")
            .env("NOA_TEST_SKILL_VERSION", revision);
        command
    };
    let common = [
        "repl",
        "--plain",
        "--trust-project-instructions",
        "--mcp-config",
        &config,
        "--strict-mcp-config",
    ];
    let mut first_args = common.to_vec();
    let mut first_command = command("one");
    if click {
        first_args.remove(1);
        first_command
            .env("TERM", "xterm")
            .env("CLAUDE_CODE_NO_FLICKER", "1")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    }
    let steps = approval_steps(click);
    first_args.extend([
        "--permission-mode",
        "default",
        "--session",
        transcript.to_str().unwrap(),
        "--settings",
        r#"{"permissions":{"deny":["Skill(docs:blocked)"]}}"#,
    ]);
    let first = terminal_sequence_with_stdout(first_command, &first_args, &steps, true);
    assert!(first.status.success(), "{:?}", text(&first));
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .context
            .mcp_skill_manifests
            .len(),
        1
    );
    let approved: Value = serde_json::from_slice(&std::fs::read(&user_settings).unwrap()).unwrap();
    let rules = approved["permissions"]["allow"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert!(
        rules[0]
            .as_str()
            .unwrap()
            .starts_with(&format!("Skill({}@sha256:", reference("guide")))
    );
    let second = terminal_sequence_with_stdout(
        command("two"),
        &[&common[..], &["--permission-mode", "default"]].concat(),
        &[
            ("noa-code> ", "Use the updated version.\n"),
            (
                "Type yes to allow once, or version to allow this version: ",
                "yes\n",
            ),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(second.status.success(), "{:?}", text(&second));
    let approved: Value = serde_json::from_slice(&std::fs::read(&user_settings).unwrap()).unwrap();
    assert!(
        approved["permissions"]["allow"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    let third = terminal_sequence_with_stdout(
        command("two"),
        &[
            &common[..],
            &[
                "--permission-mode",
                "bypassPermissions",
                "--allow-dangerously-skip-permissions",
                "--settings",
                r#"{"permissions":{"ask":["Skill(mcp__docs__*)"]}}"#,
            ],
        ]
        .concat(),
        &[
            ("noa-code> ", "Try the model-only skill.\n"),
            ("Type yes to approve: ", "no\n"),
            ("Turn interrupted. Submit a new prompt to continue.", ""),
            (
                "noa-code> ",
                "Describe the rejected action in a new turn.\n",
            ),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    assert!(third.status.success(), "{:?}", text(&third));
    assert_versioned_skill_requests(&gateway.requests(), by_uri);
    assert_eq!(
        std::fs::read_to_string(log).unwrap(),
        "one skill://guide/SKILL.md\none skill://guide/SKILL.md\ntwo skill://guide/SKILL.md\n"
    );
}

fn approval_steps(click: bool) -> Vec<(&'static str, &'static str)> {
    if click {
        vec![
            ("Enter send", "Ask the docs skill for help.\r"),
            ("[Allow this version]", "\x1b[<0;24;23M\x1b[<0;24;23m"),
            ("First loaded.", ""),
            ("Enter send", "Use the same skill again.\r"),
            ("Same version loaded.", ""),
            ("Enter send", "Try the blocked skill.\r"),
            ("Denied rule checked.", ""),
            ("Enter send", "Try the manual-only skill.\r"),
            ("Invocation flag checked.", ""),
            ("Enter send", "/exit\r"),
        ]
    } else {
        vec![
            ("Trust this workspace? [y/N] ", "y\n"),
            ("noa-code> ", "Ask the docs skill for help.\n"),
            (
                "Type yes to allow once, or version to allow this version: ",
                "version\n",
            ),
            ("noa-code> ", "Use the same skill again.\n"),
            ("noa-code> ", "Try the blocked skill.\n"),
            ("noa-code> ", "Try the manual-only skill.\n"),
            ("noa-code> ", "/exit\n"),
        ]
    }
}

fn assert_versioned_skill_requests(received: &[Value], by_uri: bool) {
    assert_eq!(received.len(), 12);
    let tools = received[0]["tools"].as_array().unwrap();
    let spec = tools.iter().find(|tool| tool["name"] == "Skill").unwrap();
    let description = spec["description"].as_str().unwrap();
    assert!(description.contains("<server>:<URI>"), "{description}");
    assert_eq!(
        description.contains("docs:model-only"),
        !by_uri,
        "{description}"
    );
    assert_eq!(description.contains("docs:guide"), !by_uri, "{description}");
    assert!(
        !description.contains("docs:blocked") && !description.contains("docs:manual-only"),
        "{description}"
    );
    let last = |index: usize| {
        received[index]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
    };
    assert!(last(1).contains("Fixture workflow guide version one"));
    assert!(last(3).contains("Fixture workflow guide version one"));
    let blocked = if by_uri {
        "is denied by permissions"
    } else {
        "invocation is disabled by permissions"
    };
    assert!(last(5).contains(blocked), "{}", last(5));
    assert!(last(7).contains("invocation is disabled by permissions"));
    assert!(last(9).contains("Fixture workflow guide version two"));
    assert!(last(11).contains("Describe the rejected action in a new turn."));
    let decision = received[11]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .find(|block| block["tool_use_id"] == "always_ask")
        .unwrap();
    assert_eq!(decision["is_error"], true);
    assert!(decision["content"].as_str().unwrap().contains("permission"));
}
