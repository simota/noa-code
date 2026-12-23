use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::sse_reply;
use crate::support::session_fixtures::advisor_pairing_error;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const CHUNK_SIZE: usize = 1024 * 1024;
const MORE: u32 = 1 << 31;

#[test]
fn team_model_worker_accepts_multiple_calls_through_private_pipes() {
    let mut worker = spawn_model_worker();
    let mut input = worker.stdin.take().unwrap();
    let mut output = worker.stdout.take().unwrap();
    let settings = json!({
            "backend":"openai",
            "api":{"key":"local-pipe-fixture","base":"not a URL"},
            "model":"gpt-5.6",
            "effort":"low",
            "trigger":null,
            "thinking":{"mode":"auto","budget":null,"display":"summarized","omit":false,"fixed_legacy":false},
            "cache_ttl":"1h"
    });
    write_frame(&mut input, settings.clone());
    assert_model_calls(&mut input, &mut output);
    assert_conversation_protocol(&mut input, &mut output);
    assert_schedule_protocol(&mut input, &mut output);

    drop(input);
    let result = worker.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );

    assert_replacement_worker_restores_the_conversation(settings);
    assert_advisor_calls_survive_the_pipes();
}

fn spawn_model_worker() -> Child {
    Command::new(env!("CARGO_BIN_EXE_noa-code"))
        .arg("team-model-worker")
        .env_clear()
        .env("TMPDIR", std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

fn write_frame(input: &mut ChildStdin, value: Value) {
    let bytes = serde_json::to_vec(&value).unwrap();
    let mut chunks = bytes.chunks(CHUNK_SIZE).peekable();
    while let Some(chunk) = chunks.next() {
        let length = chunk.len() as u32 | if chunks.peek().is_some() { MORE } else { 0 };
        input.write_all(&length.to_be_bytes()).unwrap();
        input.write_all(chunk).unwrap();
    }
}

fn read_frame(output: &mut ChildStdout) -> Value {
    let mut bytes = Vec::new();
    loop {
        let mut prefix = [0; 4];
        output.read_exact(&mut prefix).unwrap();
        let header = u32::from_be_bytes(prefix);
        let length = (header & !MORE) as usize;
        assert!((1..=CHUNK_SIZE).contains(&length), "invalid chunk length");
        let offset = bytes.len();
        bytes.resize(offset + length, 0);
        output.read_exact(&mut bytes[offset..]).unwrap();
        if header & MORE == 0 {
            return serde_json::from_slice(&bytes).unwrap();
        }
    }
}

fn tool_history() -> Value {
    json!([
        {"role":"user","blocks":[{"type":"text","text":"Inspect the fixture."}]},
        {"role":"assistant","blocks":[
            {"type":"opaque","provider":"anthropic","raw":{"type":"thinking","signature":"fixture","thinking":"長".repeat(CHUNK_SIZE)}},
            {"type":"call","id":"read-1","name":"read","input":{"path":"fixture.txt"}}
        ]},
        {"role":"user","blocks":[{"type":"result","call_id":"read-1","content":"The fixture is ready.","error":false}]},
        {"role":"assistant","blocks":[{"type":"text","text":"Inspection complete."}]}
    ])
}

fn completed() -> Value {
    json!({"stop":"end_turn","report":"Inspection complete."})
}

fn outcome(base: usize, keep: usize, messages: Value) -> Value {
    let completion = completed();
    json!({
        "history":{"base":base,"keep":keep,"messages":messages},
        "stop":completion["stop"],
        "report":completion["report"],
    })
}

fn followup_input() -> Value {
    json!({"role":"user","blocks":[
        {"type":"text","text":"Inspect again with the image."},
        {"type":"image","media_type":"image/png","data":"YQ=="}
    ]})
}

fn assert_model_calls(input: &mut ChildStdin, output: &mut ChildStdout) {
    let seed = json!({"base":0,"keep":0,"messages":[{"role":"user","blocks":[{"type":"text","text":"Hello"}]}]});
    let retain = json!({"base":1,"keep":1,"messages":[]});
    let replace = json!({"base":1,"keep":0,"messages":[{"role":"user","blocks":[{"type":"text","text":"Summary"}]}]});
    for (action, history) in [("Count", seed), ("Send", retain), ("Count", replace)] {
        write_frame(
            input,
            json!({
                "action":action,
                "system":"Fixture",
                "tools":[],
                "history":history,
                "catalog":null
            }),
        );
        let reply = read_frame(output);
        match action {
            "Count" => assert_eq!(reply, json!({"Count":null})),
            _ => {
                assert!(
                    reply["Error"]["Protocol"]
                        .as_str()
                        .unwrap()
                        .contains("cannot build request")
                );
                assert!(!reply.to_string().contains("local-pipe-fixture"));
            }
        }
    }
}

fn assert_conversation_protocol(input: &mut ChildStdin, output: &mut ChildStdout) {
    let history = tool_history();
    let followup = followup_input();
    let completion = completed();
    let mut conversation = |command| {
        write_frame(input, json!({"conversation": command}));
        read_frame(output)
    };
    let complete = json!({"action":"complete","ending":false,"outcome":outcome(4, 4, json!([]))});
    assert_eq!(
        conversation(
            json!({"action":"complete","ending":false,"outcome":outcome(1, 0, history.clone())})
        ),
        json!({"Conversation":{"idle":"Inspection complete."}})
    );
    assert!(conversation(complete.clone())["Error"]["Protocol"].is_string());
    assert_eq!(
        conversation(
            json!({"action":"wake","interrupted":false,"monitor_ready":false,"input":followup})
        ),
        json!({"Conversation":{"turn":{"stop":"end_turn","input":followup}}})
    );
    let empty = json!({"role":"user","blocks":[]});
    assert!(conversation(complete.clone())["Conversation"]["idle"].is_string());
    assert_eq!(
        conversation(
            json!({"action":"wake","interrupted":false,"monitor_ready":true,"input":empty})
        ),
        json!({"Conversation":{"turn":{"stop":"end_turn","input":empty}}})
    );
    assert!(conversation(complete.clone())["Conversation"]["idle"].is_string());
    let stopped = conversation(
        json!({"action":"wake","interrupted":true,"monitor_ready":false,"input":empty}),
    );
    assert_eq!(stopped["Conversation"]["finished"]["stop"], "interrupted");
    assert_eq!(
        stopped["Conversation"]["finished"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        conversation(json!({"action":"complete","ending":true,"outcome":outcome(4, 4, json!([]))})),
        json!({"Conversation":{"finished":completion}})
    );
}

fn assert_schedule_protocol(input: &mut ChildStdin, output: &mut ChildStdout) {
    let mut schedule = |event, restore| {
        write_frame(input, json!({"schedule":{"event":event,"restore":restore}}));
        read_frame(output)
    };
    let start = json!({"start":{"max_rounds":4,"resuming":false}});
    let tool_call = json!({"model":"tool_use"});
    let prepare = json!({"prepare_tools":[false,false]});
    let dispatch = json!({"dispatch_tools":true});
    let group_done = json!("tool_group_complete");
    let tool_done = json!({"tools":false});
    let end = json!({"model":"end_turn"});
    let blocked = json!({"stop_hook":true});
    let request = json!({"Schedule":{"request":false}});
    assert_eq!(schedule(start.clone(), json!([])), request);
    assert_eq!(
        schedule(tool_call.clone(), Value::Null),
        json!({"Schedule":"run_tools"})
    );
    assert_eq!(
        schedule(prepare.clone(), Value::Null),
        json!({"Schedule":{"prepare_tools":null}})
    );
    assert_eq!(
        schedule(dispatch.clone(), Value::Null),
        json!({"Schedule":{"run_tool":0}})
    );
    assert!(schedule(tool_done.clone(), Value::Null)["Error"]["Protocol"].is_string());
    let before_first_checkpoint = json!([start, tool_call, prepare, dispatch]);
    assert_eq!(
        schedule(group_done.clone(), before_first_checkpoint),
        json!({"Schedule":{"run_tool":1}})
    );
    assert_eq!(
        schedule(group_done.clone(), Value::Null),
        json!({"Schedule":"tools_dispatched"})
    );
    assert_eq!(schedule(tool_done.clone(), Value::Null), request);
    assert_eq!(
        schedule(end.clone(), Value::Null),
        json!({"Schedule":{"check_stop":{"active":false,"consecutive":0}}})
    );
    assert_eq!(schedule(blocked.clone(), Value::Null), request);
    assert_eq!(
        schedule(end.clone(), Value::Null),
        json!({"Schedule":{"check_stop":{"active":true,"consecutive":1}}})
    );
    assert!(schedule(tool_done.clone(), Value::Null)["Error"]["Protocol"].is_string());
    assert_eq!(
        schedule(json!({"stop_hook": false}), Value::Null),
        json!({"Schedule":"finished"})
    );

    let accepted = json!([
        start, tool_call, prepare, dispatch, group_done, group_done, tool_done, end, blocked
    ]);
    assert_eq!(schedule(json!({"model":"continue"}), accepted), request);
    assert_eq!(
        schedule(json!({"model":"continue"}), Value::Null),
        json!({"Schedule":"limit"})
    );
    let grouped = json!([
        start, tool_call, {"prepare_tools":[false,false,false,false]},
        {"dispatch_tool_groups":[1,2,1]}
    ]);
    assert_eq!(
        schedule(group_done.clone(), grouped),
        json!({"Schedule":{"run_tool_group":[1,3]}})
    );
    assert_eq!(
        schedule(group_done, Value::Null),
        json!({"Schedule":{"run_tool":3}})
    );
    assert_eq!(schedule(start, json!([])), request);
    assert_eq!(
        schedule(tool_call, Value::Null),
        json!({"Schedule":"run_tools"})
    );
    assert_eq!(
        schedule(json!({"prepare_tools":[false, true]}), Value::Null),
        json!({"Schedule":{"prepare_tools":1}})
    );
    assert_eq!(
        schedule(json!({"dispatch_tools":false}), Value::Null),
        json!({"Schedule":{"run_tool":0}})
    );
}

fn assert_replacement_worker_restores_the_conversation(settings: Value) {
    let history = tool_history();
    let followup = followup_input();
    let mut replacement = spawn_model_worker();
    let mut input = replacement.stdin.take().unwrap();
    let mut output = replacement.stdout.take().unwrap();
    write_frame(&mut input, settings);
    write_frame(
        &mut input,
        json!({"conversation":{
            "action":"wake", "interrupted":false, "monitor_ready":false, "input":followup,
            "restore":outcome(0, 0, history),
        }}),
    );
    assert_eq!(
        read_frame(&mut output),
        json!({"Conversation":{"turn":{"input":followup,"stop":"end_turn"}}})
    );
    write_frame(
        &mut input,
        json!({"action":"Count","system":"Fixture","tools":[],"catalog":null,
        "history":{"base":4,"keep":4,"messages":[followup]}}),
    );
    assert_eq!(read_frame(&mut output), json!({"Count":null}));
    drop(input);
    let result = replacement.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn assert_advisor_calls_survive_the_pipes() {
    let call = json!({"type":"server_tool_use","name":"advisor","id":"srvtoolu_worker","input":{}});
    let guidance = json!({"type":"advisor_tool_result","tool_use_id":"srvtoolu_worker",
        "content":{"type":"advisor_result","text":"Worker guidance fixture."}});
    let server = FakeAnthropic::serving(vec![
        sse_reply(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Before"}}),
            json!({"type":"content_block_start","index":1,"content_block":call}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"content_block_start","index":2,"content_block":guidance}),
            json!({"type":"content_block_start","index":3,"content_block":{"type":"text","text":"After"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]),
        reply("Followup", "end_turn"),
        advisor_pairing_error("claude-opus-4-8"),
        reply("Without the advisor", "end_turn"),
        reply("Restored without the advisor", "end_turn"),
    ]);
    let mut advisor_worker = spawn_model_worker();
    let mut input = advisor_worker.stdin.take().unwrap();
    let mut output = advisor_worker.stdout.take().unwrap();
    write_frame(
        &mut input,
        json!({
            "backend":"anthropic",
            "api":{"key":"local-pipe-fixture","base":server.base,"advisor_model":"claude-opus-4-8"},
            "model":"claude-sonnet-4-6","effort":"medium","trigger":null,
            "thinking":{"mode":"auto","budget":null,"display":"summarized","omit":false,"fixed_legacy":false},
            "cache_ttl":"1h"
        }),
    );
    write_frame(
        &mut input,
        json!({"action":"Send","system":"Fixture","tools":[],"catalog":null,
        "history":{"base":0,"keep":0,"messages":[{"role":"user","blocks":[{"type":"text","text":"Check."}]}]}}),
    );
    assert_eq!(read_frame(&mut output), json!({"Text":"Before"}));
    for block in [&call, &guidance] {
        assert_eq!(
            read_frame(&mut output),
            json!({"ServerTool":{"model":"claude-opus-4-8","block":block}})
        );
    }
    assert_eq!(read_frame(&mut output), json!({"Text":"After"}));
    let first = read_frame(&mut output);
    let blocks = first["Response"]["message"]["blocks"].as_array().unwrap();
    assert_eq!(blocks[1]["raw"], call);
    assert_eq!(blocks[2]["raw"], guidance);
    write_frame(
        &mut input,
        json!({"action":"Send","system":"Fixture","tools":[],"catalog":null,
        "advisor_model":null,"history":{"base":1,"keep":1,"messages":[
            first["Response"]["message"],
            {"role":"user","blocks":[{"type":"text","text":"Continue."}]}
        ]}}),
    );
    assert_eq!(read_frame(&mut output), json!({"Text":"Followup"}));
    assert_eq!(read_frame(&mut output)["Response"]["stop"], "end_turn");
    write_frame(
        &mut input,
        json!({"action":"Send","system":"Fixture","tools":[],"catalog":null,
        "advisor_model":"claude-opus-4-8","advisor_generation":0,"advisor_pairing_rejected":false,
        "history":{"base":3,"keep":3,"messages":[]}}),
    );
    assert_eq!(
        read_frame(&mut output),
        json!({"Text":"Without the advisor"})
    );
    assert_eq!(
        read_frame(&mut output),
        json!({"AdvisorPairingRejected":true})
    );
    assert_eq!(read_frame(&mut output)["Response"]["stop"], "end_turn");
    write_frame(
        &mut input,
        json!({"action":"Send","system":"Fixture","tools":[],"catalog":null,
        "advisor_generation":1,"advisor_pairing_rejected":true,
        "history":{"base":3,"keep":3,"messages":[]}}),
    );
    assert_eq!(
        read_frame(&mut output),
        json!({"Text":"Restored without the advisor"})
    );
    assert_eq!(read_frame(&mut output)["Response"]["stop"], "end_turn");
    let requests = server.requests();
    assert_eq!(requests[0]["tools"][0]["model"], "claude-opus-4-8");
    assert!(requests[1]["tools"].as_array().is_none_or(Vec::is_empty));
    assert_eq!(requests[1]["messages"][1]["content"][1], call);
    assert_eq!(requests[1]["messages"][1]["content"][2], guidance);
    assert_eq!(requests[2]["tools"][0]["model"], "claude-opus-4-8");
    for request in &requests[3..] {
        assert!(request["tools"].as_array().is_none_or(Vec::is_empty));
    }
    drop(input);
    assert!(advisor_worker.wait_with_output().unwrap().status.success());
}
