use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const MCP_TOOL_ELICITATION_FIXTURE: &str = r#"
answer_hook() {
    hook_id=${1#*\"id\":}
    hook_id=${hook_id%%,*}
    printf '%s\n' "$1" >> hook-calls.jsonl
    case "$1" in
        *'"event":"ElicitationResult"'*) verdict=$3 ;;
        *) verdict=$2 ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$hook_id" "$verdict"
}
while IFS= read -r request; do
    id=${request#*\"id\":}
    id=${id%%,*}
    case "$request" in
        *'"method":"initialize"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}}}}\n' "$id"
            ;;
        *'"method":"tools/list"'*)
            printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"project","inputSchema":{"type":"object"},"_meta":{"ui":{"visibility":["app"]}}},{"name":"inspect","inputSchema":{"type":"object"}}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*'"name":"project"'*)
            case "$request" in
                *'"manual":true'*) before='true' ;;
                *) before='false' ;;
            esac
            if [ -n "$4" ]; then
                : > "$4-entered"
                while [ ! -f "$5-entered" ]; do sleep 0.01; done
            fi
            printf '%s\n' '{"jsonrpc":"2.0","id":"project-form","method":"elicitation/create","params":{"message":"Choose a project.","requestedSchema":{"type":"object","properties":{"project":{"type":"string"}},"required":["project"]}}}'
            while IFS= read -r answer; do
                case "$answer" in
                    *'"method":"tools/call"'*)
                        if [ -f delay-hook ] && case "$answer" in *'"event":"Elicitation"'*) true ;; *) false ;; esac; then
                            (
                                while [ ! -f release-hook ]; do sleep 0.01; done
                                answer_hook "$answer" "$2" "$3"
                                : > hook-sent
                            ) &
                        else
                            answer_hook "$answer" "$([ "$before" = true ] && printf '%s' "$1" || printf '%s' "$2")" "$3"
                        fi
                        ;;
                    *) break ;;
                esac
            done
            printf '%s' "$answer" > "answer$4.json"
            printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"project complete"}]}}\n' "$id"
            ;;
        *'"method":"tools/call"'*'"name":"inspect"'*)
            answer_hook "$request" "$2" "$3"
            ;;
    esac
done
"#;

#[test]
fn terminal_mcp_notifies_for_a_queued_request_on_the_originating_connection() {
    let workspace = Workspace::new();
    let script = workspace.path("forms.sh");
    let url_request = json!({
        "jsonrpc":"2.0","id":"queued-link","method":"elicitation/create","params":{
            "mode":"url","message":"Connect the workspace.",
            "url":"https://example.test/connect","elicitationId":"queued"
        }
    });
    let loop_start = "            while IFS= read -r answer; do";
    let save_answer = r#"            printf '%s' "$answer" > "answer$4.json""#;
    std::fs::write(
        &script,
        MCP_TOOL_ELICITATION_FIXTURE
            .replace(r#""visibility":["app"]"#, r#""visibility":["app","model"]"#)
            .replace(loop_start, &format!("            printf '%s\\n' '{url_request}'\n{loop_start}"))
            .replace(save_answer, &format!("{save_answer}\n            IFS= read -r queued || exit 1\n            printf '%s' \"$queued\" > queued.json")),
    )
    .unwrap();
    let sequence = "\x1b]777;notify;MCP fixture;Queued request\x07";
    let hook_result = json!({"content":[{"type":"text","text":json!({
        "terminalSequence":sequence
    }).to_string()}]});
    let config = json!({"mcpServers":{"forms":{"command":"sh","args":[
        script,"{}",hook_result.to_string(),"{}"
    ]}}})
    .to_string();
    let settings = json!({"hooks":{"Notification":[{"matcher":"elicitation_url_dialog","hooks":[{
        "type":"mcp_tool","server":"forms","tool":"inspect","timeout":2,
        "input":{"event":"${hook_event_name}","kind":"${notification_type}"}
    }]}]}})
    .to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([("toolu_form", "mcp__forms__project", json!({}))]),
        reply("Received both results.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ENABLE_TOOL_SEARCH", "false")
        .env("TERM", "xterm");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--settings",
            &settings,
            "--allowedTools=mcp__forms__project",
        ],
        &[
            ("Enter send", "Use the form tool.\r"),
            (sequence, "decline\r"),
            ("Enter open, decline, or cancel:", "decline\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let first = screen.find("Choose a project.").unwrap();
    let notice = screen.find(sequence).unwrap();
    let queued = screen.find("Connect the workspace.").unwrap();
    assert!(first < notice && notice < queued, "{screen}");
    let read = |name| {
        serde_json::from_slice::<Value>(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
    };
    assert_eq!(
        read("hook-calls.jsonl")["params"]["arguments"],
        json!({"event":"Notification","kind":"elicitation_url_dialog"})
    );
    assert_eq!(read("answer.json")["result"], json!({"action":"decline"}));
    assert_eq!(read("queued.json")["result"], json!({"action":"decline"}));
}

#[test]
fn mcp_tool_elicitation_hooks_can_answer_and_rewrite_on_the_originating_connection() {
    let workspace = Workspace::new();
    let script = workspace.path("forms.sh");
    std::fs::write(&script, MCP_TOOL_ELICITATION_FIXTURE).unwrap();
    let verdict = |event, project| {
        json!({"content":[{"type":"text","text":json!({
        "hookSpecificOutput":{"hookEventName":event,"action":"accept","content":{"project":project}}
    }).to_string()}]})
    };
    let config = json!({"mcpServers":{"forms":{"command":"sh","args":[
        script,json!({"content":[{"type":"text","text":"continue"}]}).to_string(),
        verdict("Elicitation","scripted").to_string(),verdict("ElicitationResult","corrected").to_string()
    ]}}}).to_string();
    let settings = json!({"hooks":{
        "Elicitation":[{"matcher":"forms","hooks":[{
            "type":"mcp_tool","server":"forms","tool":"inspect","timeout":1,
            "input":{"event":"${hook_event_name}","source":"${mcp_server_name}","message":"${message}"}
        }]}],
        "ElicitationResult":[{"matcher":"forms","hooks":[{
            "type":"mcp_tool","server":"forms","tool":"inspect","timeout":3,
            "input":{"event":"${hook_event_name}","source":"${mcp_server_name}","project":"${content.project}"}
        }]}]
    }}).to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--settings",
            &settings,
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__forms__project,mcp__forms__inspect",
        ],
    );
    assert_eq!(
        stream.control("init", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );
    let call = |manual| json!({"subtype":"mcp_call","tool":"mcp__forms__project","arguments":{"manual":manual}});
    let answer = || -> Value {
        serde_json::from_slice(&std::fs::read(workspace.path("answer.json")).unwrap()).unwrap()
    };
    stream.send(json!({"type":"control_request","request_id":"automatic","request":call(false)}));
    let result = stream.event();
    assert_eq!(result["response"]["request_id"], "automatic", "{result}");
    assert_eq!(
        answer()["result"],
        json!({"action":"accept","content":{"project":"scripted"}})
    );

    stream.send(json!({"type":"control_request","request_id":"manual","request":call(true)}));
    let prompt = stream.event();
    assert_eq!(prompt["request"]["subtype"], "elicitation", "{prompt}");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":prompt["request_id"],
        "response":{"action":"accept","content":{"project":"entered"}}
    }}));
    assert_eq!(stream.event()["response"]["request_id"], "manual");
    assert_eq!(
        answer()["result"],
        json!({"action":"accept","content":{"project":"corrected"}})
    );
    std::fs::write(workspace.path("delay-hook"), "").unwrap();
    stream.send(json!({"type":"control_request","request_id":"timeout","request":call(false)}));
    let prompt = stream.event();
    assert_eq!(prompt["request"]["subtype"], "elicitation", "{prompt}");
    std::fs::write(workspace.path("release-hook"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("hook-sent").is_file() {
        assert!(Instant::now() < deadline, "late hook response was not sent");
        std::thread::sleep(Duration::from_millis(10));
    }
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":prompt["request_id"],
        "response":{"action":"accept","content":{"project":"after timeout"}}
    }}));
    assert_eq!(stream.event()["response"]["request_id"], "timeout");
    assert_eq!(
        answer()["result"],
        json!({"action":"accept","content":{"project":"corrected"}})
    );
    let calls: Vec<Value> = std::fs::read_to_string(workspace.path("hook-calls.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["params"]["arguments"].clone())
        .collect();
    assert_eq!(
        calls,
        [
            json!({"event":"Elicitation","source":"forms","message":"Choose a project."}),
            json!({"event":"Elicitation","source":"forms","message":"Choose a project."}),
            json!({"event":"ElicitationResult","source":"forms","project":"entered"}),
            json!({"event":"Elicitation","source":"forms","message":"Choose a project."}),
            json!({"event":"ElicitationResult","source":"forms","project":"after timeout"}),
        ]
    );
    stream.finish();
}

#[test]
fn mcp_tool_elicitation_hooks_can_call_each_others_busy_server() {
    let workspace = Workspace::new();
    let script = workspace.path("forms.sh");
    std::fs::write(&script, MCP_TOOL_ELICITATION_FIXTURE).unwrap();
    let definition = |name, other| {
        let verdict = json!({"hookSpecificOutput":{
            "hookEventName":"Elicitation","action":"accept","content":{"project":name}
        }});
        let result = json!({"content":[{"type":"text","text":verdict.to_string()}]}).to_string();
        json!({"command":"sh","args":[script,"",result,"",name,other]})
    };
    let config = json!({"mcpServers":{"first":definition("first","second"),"second":definition("second","first")}}).to_string();
    let settings = json!({"hooks":{"Elicitation":[
        {"matcher":"first","hooks":[{"type":"mcp_tool","server":"second","tool":"inspect","timeout":5}]},
        {"matcher":"second","hooks":[{"type":"mcp_tool","server":"first","tool":"inspect","timeout":5}]}
    ]}}).to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--settings",
            &settings,
            "--strict-mcp-config",
            "--mcp-config",
            &config,
            "--allowedTools=mcp__first__project,mcp__first__inspect,mcp__second__project,mcp__second__inspect",
        ],
    );
    assert_eq!(
        stream.control("init", json!({"subtype":"initialize"}))["subtype"],
        "success"
    );
    for name in ["first", "second"] {
        stream.send(
            json!({"type":"control_request","request_id":name,"request":{
                "subtype":"mcp_call","tool":format!("mcp__{name}__project"),"arguments":{}
            }}),
        );
    }
    let mut call_ids = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let response = stream.event();
        assert_eq!(response["type"], "control_response", "{response}");
        assert_eq!(response["response"]["subtype"], "success", "{response}");
        call_ids.insert(
            response["response"]["request_id"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    assert_eq!(call_ids, ["first".into(), "second".into()].into());
    for (name, expected) in [("first", "second"), ("second", "first")] {
        let reply: Value = serde_json::from_slice(
            &std::fs::read(workspace.path(&format!("answer{name}.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            reply["result"],
            json!({"action":"accept","content":{"project":expected}})
        );
    }
    stream.finish();
}
