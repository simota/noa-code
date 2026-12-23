use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn print_message_display_renders_api_failures_in_the_requested_format() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{"MessageDisplay":[{"hooks":[
        {"type":"command","command": concat!(
            "cat >/dev/null; printf '%s' '{\"hookSpecificOutput\":{",
            "\"hookEventName\":\"MessageDisplay\",\"displayContent\":\"fixture error\"}}'"
        )}
    ]}]}});
    for flags in [
        Vec::new(),
        vec!["--output-format", "json"],
        vec!["--output-format", "json", "--verbose"],
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .args([
                "-p",
                "--no-session-persistence",
                "--settings",
                &settings.to_string(),
            ])
            .args(&flags)
            .arg("Run the fixture")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
        assert!(stderr.is_empty(), "{stderr}");
        if flags.is_empty() {
            assert_eq!(stdout, "fixture error\n");
        } else {
            let data: Value = serde_json::from_str(&stdout).unwrap();
            let result = if let Some(events) = data.as_array() {
                assert_eq!(events.len(), 3);
                assert_eq!(events[1]["message"]["content"][0]["text"], "fixture error");
                &events[2]
            } else {
                &data
            };
            assert_eq!(result["result"], "fixture error");
            assert_eq!(result["is_error"], true);
        }
    }
}

#[test]
fn sdk_message_display_transforms_failed_replies_and_bypasses_local_commands() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--no-session-persistence"],
        &[("ANTHROPIC_BASE_URL", "invalid fixture endpoint")],
    );
    assert_eq!(stream.control("init", json!({
        "subtype":"initialize","hooks":{
            "MessageDisplay":[
                {"matcher":"never-matches","hookCallbackIds":["display"],"onFailure":"block"},
                {"hookCallbackIds":["timeout"],"timeout":0.25,"onFailure":"block"}
            ],
            "StopFailure":[{"hookCallbackIds":["failure"]}]
        }
    }))["subtype"], "success");
    let answer = |stream: &mut PrintStream, call: &Value, output: Value| {
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":call["request_id"],"response":output
        }}));
    };
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
    assert_eq!(stream.event()["subtype"], "init");
    assert_eq!(stream.event()["type"], "assistant");
    assert_eq!(stream.event()["type"], "result");

    let mut previous_ids = None;
    for (replacement, expire) in [
        ("fixture replacement", false),
        ("", false),
        ("discarded", true),
    ] {
        stream.send(json!({"type":"user","message":{"role":"user","content":"Run the fixture"}}));
        let init = stream.until("system");
        assert_eq!(init["subtype"], "init");
        let calls = [
            stream.until("control_request"),
            stream.until("control_request"),
        ];
        let display = calls
            .iter()
            .find(|call| call["request"]["callback_id"] == "display")
            .unwrap();
        let timed = calls
            .iter()
            .find(|call| call["request"]["callback_id"] == "timeout")
            .unwrap();
        let input = &display["request"]["input"];
        assert_eq!(input, &timed["request"]["input"]);
        assert_eq!(input["cwd"], json!(workspace.0));
        assert_eq!(input["session_id"], init["session_id"]);
        assert_eq!(input["index"], 0);
        assert_eq!(input["final"], true);
        assert_eq!(input["hook_event_name"], "MessageDisplay");
        assert!(input["delta"].as_str().unwrap().starts_with("API Error: "));
        assert!(input.get("permission_mode").is_none());
        let ids = ["turn_id", "message_id", "prompt_id"]
            .map(|key| input[key].as_str().unwrap().to_owned());
        assert!(ids.iter().all(|id| id.len() == 36));
        assert_ne!(ids[0], ids[1]);
        if let Some(previous) = previous_ids.replace(ids) {
            assert!(
                previous
                    .iter()
                    .zip(previous_ids.as_ref().unwrap())
                    .all(|(old, new)| old != new)
            );
        }
        assert_eq!(
            display["request"]["tool_use_id"],
            format!("{}-0", input["message_id"].as_str().unwrap())
        );
        answer(
            &mut stream,
            display,
            json!({
                "hookSpecificOutput":{"hookEventName":"MessageDisplay","displayContent":replacement},
                "continue":false,"systemMessage":"hidden"
            }),
        );
        let expected = if expire {
            let canceled = stream.event();
            assert_eq!(canceled["type"], "control_cancel_request");
            assert_eq!(canceled["request_id"], timed["request_id"]);
            input["delta"].as_str().unwrap()
        } else {
            answer(&mut stream, timed, json!({}));
            replacement
        };
        if !expected.is_empty() {
            let assistant = stream.event();
            assert_eq!(assistant["type"], "assistant");
            assert_eq!(assistant["message"]["model"], "<synthetic>");
            assert_eq!(assistant["is_api_error_message"], true);
            assert_eq!(
                assistant["message"]["content"],
                json!([{"type":"text","text":expected}])
            );
        }
        let failure = stream.event();
        assert_eq!(failure["request"]["callback_id"], "failure");
        assert_eq!(
            failure["request"]["input"]["last_assistant_message"],
            input["delta"]
        );
        answer(&mut stream, &failure, json!({}));
        let result = stream.event();
        assert_eq!(result["type"], "result");
        assert_eq!(result["is_error"], true);
        assert_eq!(result["terminal_reason"], "api_error");
        assert_eq!(result["stop_reason"], "stop_sequence");
        assert_eq!(result["result"], expected);
    }
    stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
    assert_eq!(stream.event()["subtype"], "init");
    assert_eq!(stream.event()["type"], "assistant");
    assert_eq!(stream.event()["type"], "result");
    stream.finish();
}
