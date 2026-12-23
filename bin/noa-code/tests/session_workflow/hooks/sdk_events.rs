use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_async_hook_lifecycle_streams_results_and_reports_shutdown_cancellation() {
    for include_hook_events in [false, true] {
        let workspace = Workspace::new();
        let settings = json!({"hooks":{
            "SessionStart":[{"matcher":"startup","hooks":[{
                "type":"command","async":true,
                "command":"printf 'finished stdout\\n'; printf 'finished stderr\\n' >&2",
            },{
                "type":"command","async":true,
                "command":"printf 'partial stdout\\n'; printf 'partial stderr\\n' >&2; sleep 12",
            },{
                "type":"command","asyncRewake":true,"timeout":1,
                "command":"printf 'timed out hook\\n'; sleep 12",
            },{
                "type":"command","async":true,"args":[],
                "command":"./fixture-hook-program-does-not-exist",
            }]}],
            "UserPromptSubmit":[{"hooks":[{
                "type":"command","async":true,
                "command":"printf 'failed hook\\n'; exit 3",
            },{
                "type":"command",
                "command":"while [ ! -f release-prompt ]; do sleep .02; done",
                "timeout":6,
            }]}]
        }})
        .to_string();
        let server = FakeAnthropic::answering(&["Hook fixture response."]);
        let mut flags = vec!["--settings", &settings, "--model", "claude-sonnet-5-5"];
        if include_hook_events {
            flags.push("--include-hook-events");
        }
        let mut stream = PrintStream::start_with(&workspace, &server, &flags);
        stream.send(json!({"type":"user","message":{"role":"user","content":"Test hook events."}}));
        let mut events = Vec::new();
        while !events.iter().any(|event: &Value| {
            event["subtype"] == "hook_progress" && event["stdout"] == "partial stdout\n"
        }) || !events.iter().any(|event| {
            event["subtype"] == "hook_response" && event["stdout"] == "timed out hook\n"
        }) {
            let event = stream.event();
            assert_ne!(event["type"], "result", "{event}");
            events.push(event);
        }
        let progress = events
            .iter()
            .find(|event| {
                event["subtype"] == "hook_progress" && event["stdout"] == "partial stdout\n"
            })
            .unwrap()
            .clone();
        assert_eq!(progress["hook_name"], "SessionStart:startup");
        assert_eq!(progress["stderr"], "partial stderr\n");
        std::fs::write(workspace.path("release-prompt"), "").unwrap();
        let result = loop {
            let event = stream.event();
            if event["type"] == "result" {
                break event;
            }
            events.push(event);
        };
        assert_eq!(result["result"], "Hook fixture response.", "{result}");
        drop(stream.child.stdin.take());
        let cancelled = loop {
            let event = stream.event();
            events.push(event.clone());
            if event["subtype"] == "hook_response" && event["outcome"] == "cancelled" {
                break event;
            }
        };
        stream.finish();
        assert_eq!(cancelled["hook_id"], progress["hook_id"]);
        assert_eq!(cancelled["exit_code"], 1);
        assert_eq!(cancelled["output"], "partial stdout\npartial stderr\n");
        assert_eq!(cancelled["session_id"], result["session_id"]);
        let finished = events
            .iter()
            .find(|event| event["subtype"] == "hook_response" && event["outcome"] == "success")
            .unwrap();
        assert_eq!(finished["hook_event"], "SessionStart");
        assert_eq!(finished["output"], "finished stdout\nfinished stderr\n");
        assert_eq!(finished["exit_code"], 0);
        let timed_out = events
            .iter()
            .find(|event| {
                event["subtype"] == "hook_response" && event["stdout"] == "timed out hook\n"
            })
            .unwrap();
        assert_eq!(timed_out["outcome"], "cancelled");
        assert_eq!(timed_out["exit_code"], 1);
        let spawn_error = events
            .iter()
            .find(|event| {
                event["subtype"] == "hook_response"
                    && event["hook_event"] == "SessionStart"
                    && event["outcome"] == "error"
            })
            .unwrap();
        assert_eq!(spawn_error["exit_code"], 1);
        assert_eq!(spawn_error["output"], "");
        for response in [finished, &cancelled, timed_out, spawn_error] {
            assert_eq!(
                events
                    .iter()
                    .filter(|event| {
                        event["subtype"] == "hook_started"
                            && event["hook_id"] == response["hook_id"]
                    })
                    .count(),
                1
            );
        }
        let submit = events
            .iter()
            .filter(|event| event["hook_event"] == "UserPromptSubmit")
            .collect::<Vec<_>>();
        if include_hook_events {
            assert_eq!(submit.len(), 4, "{submit:?}");
            let response = submit
                .iter()
                .find(|event| event["stdout"] == "failed hook\n")
                .unwrap();
            assert_eq!(response["subtype"], "hook_response");
            assert_eq!(response["outcome"], "error");
            assert_eq!(response["exit_code"], 3);
            assert!(submit.iter().any(|event| {
                event["subtype"] == "hook_started" && event["hook_id"] == response["hook_id"]
            }));
        } else {
            assert!(submit.is_empty(), "{submit:?}");
        }
    }
}

#[test]
fn sdk_synchronous_hook_events_stream_before_prompt_decisions_finish() {
    for include_hook_events in [false, true] {
        let workspace = Workspace::new();
        let settings = json!({"hooks":{
            "SessionStart":[{"matcher":"startup","hooks":[{
                "type":"command","timeout":6,
                "command":concat!(
                    "printf 'startup fixture context\\n'; printf 'startup fixture stderr\\n' >&2; ",
                    "while [ ! -f release-startup ]; do sleep .02; done"
                ),
            }]}],
            "UserPromptSubmit":[{"hooks":[{
                "type":"command",
                "command":concat!(
                    "case \"$(cat)\" in *'Reject this turn'*) ",
                    "printf 'fixture rejection\\n' >&2; exit 2;; esac"
                ),
            }]}],
        }})
        .to_string();
        let server = FakeAnthropic::answering(&["Accepted turn."]);
        let mut flags = vec!["--settings", &settings, "--model", "claude-sonnet-5-5"];
        if include_hook_events {
            flags.push("--include-hook-events");
        }
        let mut stream = PrintStream::start_with(&workspace, &server, &flags);
        stream.send(json!({"type":"user","message":{"role":"user","content":"Reject this turn."}}));
        let mut hook_id = None;
        let progress = loop {
            let event = stream.event();
            assert_ne!(event["type"], "result", "{event}");
            if event["subtype"] == "hook_started" && event["hook_event"] == "SessionStart" {
                assert_eq!(event["hook_name"], "SessionStart:startup");
                hook_id = Some(event["hook_id"].clone());
            }
            if event["subtype"] == "hook_progress" && event["hook_event"] == "SessionStart" {
                break event;
            }
        };
        assert_eq!(Some(&progress["hook_id"]), hook_id.as_ref());
        assert_eq!(progress["stdout"], "startup fixture context\n");
        assert_eq!(progress["stderr"], "startup fixture stderr\n");
        assert!(server.requests().is_empty());
        std::fs::write(workspace.path("release-startup"), "").unwrap();
        let mut completed_start = false;
        let mut submit = Vec::new();
        let rejected = loop {
            let event = stream.event();
            if event["subtype"] == "hook_response" && event["hook_event"] == "SessionStart" {
                assert_eq!(event["hook_id"], progress["hook_id"]);
                assert_eq!(event["exit_code"], 0);
                assert_eq!(event["outcome"], "success");
                completed_start = true;
            }
            if event["hook_event"] == "UserPromptSubmit" {
                submit.push(event.clone());
            }
            if event["type"] == "result" {
                break event;
            }
        };
        assert!(completed_start);
        assert_eq!(rejected["num_turns"], 0, "{rejected}");
        assert!(
            rejected["result"]
                .as_str()
                .unwrap()
                .contains("fixture rejection"),
            "{rejected}"
        );
        assert!(server.requests().is_empty());
        if include_hook_events {
            assert_eq!(submit.len(), 2, "{submit:?}");
            assert_eq!(submit[0]["subtype"], "hook_started");
            assert_eq!(submit[1]["subtype"], "hook_response");
            assert_eq!(submit[0]["hook_id"], submit[1]["hook_id"]);
            assert_eq!(submit[1]["exit_code"], 2);
            assert_eq!(submit[1]["outcome"], "error");
            assert_eq!(submit[1]["stderr"], "fixture rejection\n");
        } else {
            assert!(submit.is_empty(), "{submit:?}");
        }
        stream.send(json!({"type":"user","message":{"role":"user","content":"Accept this turn."}}));
        let result = stream.until("result");
        assert_eq!(result["result"], "Accepted turn.", "{result}");
        stream.finish();
        let requests = server.requests();
        assert_eq!(requests.len(), 1, "{requests:?}");
        assert!(
            requests[0]["messages"]
                .to_string()
                .contains("startup fixture context")
        );
    }
}

#[test]
fn sdk_session_start_reports_json_validation_errors_without_using_their_context() {
    let workspace = Workspace::new();
    let malformed = r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"syntax fixture"},}"#;
    let wrong_type = r#"{"systemMessage":7,"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"type fixture"}}"#;
    let bad_paths = r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","watchPaths":[17],"additionalContext":"paths fixture"}}"#;
    let wrong_event = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","additionalContext":"wrong event fixture"}}"#;
    let multi_json = "{\"status\":\"starting\"}\n{\"systemMessage\":\"multi json fixture\"}";
    let plain = r#"{"systemMessage":"plain text fixture""#;
    let exit_one = r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"nonzero exit context"}}"#;
    let blocked_exit = r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"blocked exit fixture"}}"#;
    let invalid_exit_two = r#"{"systemMessage":7,"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"exit two fixture"}}"#;
    let hooks: Vec<_> = [
        (malformed, "0", "continue"),
        (wrong_type, "0", "continue"),
        (bad_paths, "0", "continue"),
        (wrong_event, "0", "continue"),
        (multi_json, "0", "continue"),
        (plain, "0", "continue"),
        (exit_one, "1", "continue"),
        (blocked_exit, "1", "block"),
        (invalid_exit_two, "2", "continue"),
    ]
    .into_iter()
    .map(|(payload, code, on_failure)| {
        json!({
            "type":"command","command":"/bin/sh","onFailure":on_failure,
            "args":["-c","printf '%s' \"$1\"; printf '%s' 'original stderr' >&2; exit \"$2\"",
                    "session-start-fixture",payload,code],
        })
    })
    .collect();
    let settings =
        json!({"hooks":{"SessionStart":[{"matcher":"startup","hooks":hooks}]}}).to_string();
    let server = FakeAnthropic::answering(&["Startup survived."]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &["--settings", &settings, "--model", "claude-sonnet-5-5"],
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Start the session."}}));
    let mut responses = Vec::new();
    loop {
        let event = stream.event();
        if event["type"] == "result" {
            assert_eq!(event["result"], "Startup survived.", "{event}");
            break;
        }
        if event["subtype"] == "hook_response" {
            responses.push(event);
        }
    }
    stream.finish();
    assert_eq!(responses.len(), 9, "{responses:?}");
    for (payload, diagnostic) in [
        (malformed, "not valid JSON"),
        (wrong_type, "systemMessage"),
        (bad_paths, "hookSpecificOutput.watchPaths"),
        (multi_json, "not valid JSON"),
    ] {
        let response = responses
            .iter()
            .find(|event| event["stdout"] == payload)
            .unwrap();
        assert_eq!(response["outcome"], "error", "{response}");
        assert_eq!(response["exit_code"], 0);
        assert!(
            response["stderr"].as_str().unwrap().contains(diagnostic),
            "{response}"
        );
        assert_eq!(response["output"], format!("{payload}original stderr"));
    }
    let mismatch = responses
        .iter()
        .find(|event| event["stdout"] == "")
        .unwrap();
    assert_eq!(mismatch["outcome"], "error");
    assert_eq!(mismatch["exit_code"], 1);
    assert!(mismatch["stderr"].as_str().unwrap().contains("PreToolUse"));
    let accepted = responses
        .iter()
        .find(|event| event["stdout"] == plain)
        .unwrap();
    assert_eq!(accepted["outcome"], "success");
    let nonzero = responses
        .iter()
        .find(|event| event["stdout"] == exit_one)
        .unwrap();
    assert_eq!(nonzero["exit_code"], 1);
    assert_eq!(nonzero["outcome"], "error");
    let exit_two = responses
        .iter()
        .find(|event| event["stdout"] == invalid_exit_two)
        .unwrap();
    assert_eq!(exit_two["exit_code"], 2);
    assert_eq!(exit_two["outcome"], "error");
    assert_eq!(exit_two["stderr"], "original stderr");
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    let messages = requests[0]["messages"].to_string();
    assert!(messages.contains("plain text fixture"));
    assert!(messages.contains("nonzero exit context"));
    for marker in [
        "syntax fixture",
        "type fixture",
        "paths fixture",
        "wrong event fixture",
        "multi json fixture",
        "blocked exit fixture",
        "exit two fixture",
    ] {
        assert!(!messages.contains(marker), "{messages}");
    }
}

#[test]
fn sdk_interrupt_reports_a_cancelled_synchronous_hook() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command",
        "command":"printf 'interrupt fixture stdout\\n'; printf 'interrupt fixture stderr\\n' >&2; sleep 12",
    }]}]}}).to_string();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--settings",
            &settings,
            "--include-hook-events",
            "--model",
            "claude-sonnet-5-5",
        ],
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Interrupt this hook."}}));
    let progress = loop {
        let event = stream.event();
        assert_ne!(event["type"], "result", "{event}");
        if event["subtype"] == "hook_progress" && event["hook_event"] == "UserPromptSubmit" {
            break event;
        }
    };
    stream.send(json!({
        "type":"control_request", "request_id":"interrupt-hook", "request":{"subtype":"interrupt"},
    }));
    let mut acknowledged = false;
    let mut cancelled = false;
    while !acknowledged || !cancelled {
        let event = stream.event();
        if event["type"] == "control_response"
            && event["response"]["request_id"] == "interrupt-hook"
        {
            assert_eq!(event["response"]["subtype"], "success");
            acknowledged = true;
        }
        if event["subtype"] == "hook_response" && event["hook_id"] == progress["hook_id"] {
            assert_eq!(event["outcome"], "cancelled");
            assert_eq!(event["exit_code"], 1);
            assert_eq!(event["stdout"], "interrupt fixture stdout\n");
            assert_eq!(event["stderr"], "interrupt fixture stderr\n");
            cancelled = true;
        }
    }
    drop(stream.child.stdin.take());
    assert_eq!(stream.child.wait().unwrap().code(), Some(1));
    stream.reader.join().unwrap();
}
