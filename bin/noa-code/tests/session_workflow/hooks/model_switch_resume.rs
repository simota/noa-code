use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::terminal::run_on_terminal;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_model_switch_callbacks_time_out_without_interrupting_the_running_turn() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence"]);
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["prompt"]}],
            "PreModelSwitch":[{"hookCallbackIds":["before"],"timeout":0.2}],
            "PostModelSwitch":[{"hookCallbackIds":["after"]}]
        }}),
    );
    assert_eq!(initialized["response"]["hooks_applied"], true);
    stream.send(json!({"type":"user","message":{"role":"user","content":"Hold this turn."}}));
    let prompt = stream.until("control_request");
    assert_eq!(prompt["request"]["callback_id"], "prompt");
    stream.send(
        json!({"type":"control_request","request_id":"switch","request":{
            "subtype":"set_model","model":"sonnet"
        }}),
    );
    let before = stream.until("control_request");
    assert_eq!(before["request"]["callback_id"], "before");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":prompt["request_id"],
        "response":{"continue":false,"stopReason":"fixture stop"}
    }}));
    let mut denied = false;
    let mut canceled = false;
    let mut stopped = false;
    while !(denied && canceled && stopped) {
        let event = stream.event();
        match event["type"].as_str() {
            Some("control_response") => {
                assert!(
                    canceled,
                    "callback cancellation must precede the switch error"
                );
                assert_eq!(
                    event["response"],
                    json!({
                        "subtype":"error","request_id":"switch","error_code":"blocked_by_hook",
                        "model":"claude-opus-5-5",
                        "error":"Model switch blocked by a PreModelSwitch hook: a PreModelSwitch hook failed before answering"
                    })
                );
                denied = true;
            }
            Some("control_cancel_request") => {
                assert_eq!(event["request_id"], before["request_id"]);
                canceled = true;
            }
            Some("result") => {
                assert_eq!(event["num_turns"], 0);
                stopped = true;
            }
            Some("control_request") => panic!("unexpected callback {event}"),
            _ => {}
        }
    }
    stream.send(
        json!({"type":"control_request","request_id":"patch","request":{
            "subtype":"apply_flag_settings","settings":{"model":"sonnet"}
        }}),
    );
    let before = stream.until("control_request");
    assert_eq!(before["request"]["callback_id"], "before");
    let cancel = stream.event();
    assert_eq!(
        cancel,
        json!({"type":"control_cancel_request","request_id":before["request_id"]})
    );
    let denied = stream.until("control_response");
    assert_eq!(
        denied["response"],
        json!({
            "subtype":"error","request_id":"patch",
            "error":"Model switch blocked by a PreModelSwitch hook: a PreModelSwitch hook failed before answering"
        })
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"/model sonnet"}}));
    let before = stream.until("control_request");
    assert_eq!(before["request"]["callback_id"], "before");
    let cancel = stream.event();
    assert_eq!(
        cancel,
        json!({"type":"control_cancel_request","request_id":before["request_id"]})
    );
    let denied = stream.until("result");
    assert_eq!(
        denied["result"],
        "Model switch to Sonnet 5.5 was blocked by a PreModelSwitch hook: a PreModelSwitch hook failed before answering"
    );
    stream.finish();
}

#[test]
fn sdk_plan_mode_model_switches_send_post_hooks_and_keep_the_latest_guidance() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::Block;

    let workspace = Workspace::new();
    let transcript = workspace.path("plan-model.jsonl");
    drop(
        Session::create(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "opusplan".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: String::new(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let settings = json!({"hooks":{
        "PreModelSwitch":[{"hooks":[{"type":"command","command":"touch unexpected-pre-hook; exit 2"}]}],
        "PostModelSwitch":[
            {"matcher":"claude-sonnet-5-5","hooks":[{"type":"command","command":"cat > leave-plan.json"}]}
        ]
    }}).to_string();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &[
            "--resume",
            transcript.to_str().unwrap(),
            "--settings",
            &settings,
        ],
        &[("ANTHROPIC_BASE_URL", "invalid fixture endpoint")],
    );
    let init = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["prompt"]}],
            "PreModelSwitch":[{"hookCallbackIds":["before"]}],
            "PostModelSwitch":[
                {"matcher":"^claude-opus-5-5$","hookCallbackIds":["enter"]},
                {"matcher":"^claude-sonnet-5-5$","hookCallbackIds":["leave"]}
            ]
        }}),
    );
    assert_eq!(init["response"]["hooks_applied"], true);
    let set_mode = |stream: &mut PrintStream, id, mode| {
        stream.send(json!({"type":"control_request","request_id":id,"request":{
            "subtype":"set_permission_mode","mode":mode
        }}));
        let event = stream.event();
        assert_eq!(event["type"], "control_response", "{event}");
        assert_eq!(
            event["response"],
            json!({
                "subtype":"success","request_id":id,"response":{"mode":mode}
            })
        );
    };
    set_mode(&mut stream, "enter", "plan");
    let enter = stream.until("control_request");
    set_mode(&mut stream, "same-mode", "plan");
    stream.send(stream_user(
        "e67dc7ad-f157-41b9-a0ef-b97f30000126",
        json!("Continue with the execution model."),
    ));
    let prompt = stream.until("control_request");
    assert_eq!(prompt["request"]["callback_id"], "prompt");
    set_mode(&mut stream, "leave", "default");
    let leave = stream.until("control_request");
    assert!(enter["request"]["input"].get("prompt_id").is_none());
    assert!(prompt["request"]["input"]["prompt_id"].is_string());
    assert_eq!(
        leave["request"]["input"]["prompt_id"],
        prompt["request"]["input"]["prompt_id"]
    );
    for (call, id, from, to) in [
        (&enter, "enter", "claude-sonnet-5-5", "claude-opus-5-5"),
        (&leave, "leave", "claude-opus-5-5", "claude-sonnet-5-5"),
    ] {
        let request = &call["request"];
        assert_eq!(request["callback_id"], id);
        assert_eq!(request["input"]["hook_event_name"], "PostModelSwitch");
        assert_eq!(request["input"]["source"], "auto");
        assert_eq!(request["input"]["requested_model"], Value::Null);
        assert_eq!(request["input"]["from_model"], from);
        assert_eq!(request["input"]["to_model"], to);
        assert_eq!(request["input"]["transcript_path"], json!(transcript));
    }

    for (call, guidance) in [(enter, "plan guidance"), (leave, "execution guidance")] {
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":call["request_id"],"response":{
                "hookSpecificOutput":{"hookEventName":"PostModelSwitch","additionalContext":guidance}
            }
        }}));
    }
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":prompt["request_id"],"response":{}
    }}));
    loop {
        let event = stream.event();
        if event["type"] == "result" {
            assert_eq!(event["is_error"], true);
            break;
        }
        assert_ne!(event["type"], "control_request", "{event}");
    }
    let saved = Session::read(&transcript).unwrap();
    assert_eq!(saved.config.model, "opusplan");
    let context: Vec<_> = saved
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ModelContext(text) if text.contains("PostModelSwitch") => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        context,
        [
            "<system-reminder>\nPostModelSwitch hook context:\nexecution guidance\n</system-reminder>"
        ]
    );
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("leave-plan.json")).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "PostModelSwitch");
    assert_eq!(input["to_model"], "claude-sonnet-5-5");
    assert!(!workspace.path("unexpected-pre-hook").exists());
    drop(stream.child.stdin.take());
    stream.child.wait().unwrap();
    stream.reader.join().unwrap();
}

#[test]
fn startup_restore_fires_post_model_switch_for_a_saved_model_with_history() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    for (case, successful, extra, initial, expects_post) in [
        ("resume", true, vec![], None, true),
        (
            "stream",
            true,
            vec![
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
            ],
            None,
            true,
        ),
        ("continue", true, vec!["--continue"], None, true),
        ("fork", true, vec!["--fork-session"], None, true),
        ("same", true, vec![], Some("sonnet"), false),
        ("override", true, vec!["--model", "haiku"], None, false),
        ("empty", false, vec![], None, false),
    ] {
        let workspace = Workspace::new();
        let id = "e83afbe0-d4ae-4302-aabe-35fcd72300f6";
        let transcript = workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"));
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let config = SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "default".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        };
        if successful {
            let mut session = Session::save(
                &transcript,
                config,
                &[
                    Message {
                        role: Role::User,
                        blocks: vec![Block::Text("Fixture question.".into())],
                    },
                    Message {
                        role: Role::Assistant,
                        blocks: vec![Block::Text("Fixture answer.".into())],
                    },
                ],
                Some(&StopReason::EndTurn),
            )
            .unwrap();
            session.complete("Fixture answer.").unwrap();
        } else {
            drop(Session::create(&transcript, config).unwrap());
        }
        let mut settings = json!({"hooks":{
            "PreModelSwitch":[{"hooks":[{"type":"command","command":"touch unexpected-pre; exit 2"}]}],
            "PostModelSwitch":[{"matcher":"^claude-sonnet-5-5$","hooks":[{"type":"command","command":"cat > restored.json"}]}]
        }});
        if let Some(model) = initial {
            settings["model"] = json!(model);
        }
        if case == "stream" {
            settings["env"] = json!({
                "ANTHROPIC_AUTH_TOKEN":"fixture",
                "ANTHROPIC_BASE_URL":"invalid fixture endpoint"
            });
            settings["hooks"]["SessionStart"] = json!([{"matcher":"resume","hooks":[{
                "type":"command","command":"sleep 0.05; touch started"
            }]}]);
            settings["hooks"]["PostModelSwitch"][0]["hooks"][0]["command"] =
                json!("test -f started && cat > restored.json");
        }
        let settings = settings.to_string();
        let mut args = vec![
            "-p",
            "--settings",
            &settings,
            "--cwd",
            workspace.0.to_str().unwrap(),
        ];
        if case != "continue" {
            args.extend(["--resume", transcript.to_str().unwrap()]);
        }
        args.extend(extra);
        let input = if case == "stream" {
            format!(
                "{}\n{}\n",
                json!({
                    "type":"control_request","request_id":"init","request":{
                        "subtype":"initialize","hooks":{"PostModelSwitch":[{"hookCallbackIds":["late"]}]}
                    }
                }),
                stream_user("e83afbe0-d4ae-4302-aabe-35fcd72300f7", json!("/model"))
            )
        } else {
            args.push("/model");
            String::new()
        };
        let before = std::fs::read(&transcript).unwrap();
        let output = noa_code_in_state(None, &args, &input, None, Some(&workspace.0));
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{case}\n{stdout}\n{stderr}");
        assert!(!workspace.path("unexpected-pre").exists(), "{case}");
        assert!(!stdout.contains("\"callback_id\""), "{case}\n{stdout}");
        assert_eq!(
            workspace.path("restored.json").is_file(),
            expects_post,
            "{case}\n{stdout}\n{stderr}"
        );
        if expects_post {
            let input: Value =
                serde_json::from_slice(&std::fs::read(workspace.path("restored.json")).unwrap())
                    .unwrap();
            assert_eq!(input["source"], "resume");
            assert_eq!(input["hook_event_name"], "PostModelSwitch");
            assert_eq!(input["from_model"], "claude-opus-5-5");
            assert_eq!(input["to_model"], "claude-sonnet-5-5");
            assert_eq!(input["requested_model"], "claude-sonnet-5-5");
            if case != "fork" {
                assert_eq!(input["transcript_path"], json!(transcript));
            }
        }
        assert_eq!(std::fs::read(&transcript).unwrap(), before, "{case}");
    }
}

#[test]
fn interactive_resume_model_switch_hooks_use_the_previous_model_and_next_request() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::Block;

    let workspace = Workspace::new();
    let transcript = workspace.path("previous-model.jsonl");
    drop(
        Session::create(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: "Fixture.".into(),
                agent: None,
            },
        )
        .unwrap(),
    );
    let settings = json!({"hooks":{
        "PreModelSwitch":[{"hooks":[{"type":"command","command":"touch unexpected-pre; exit 2"}]}],
        "PostModelSwitch":[{"matcher":"claude-sonnet-5-5","hooks":[{
            "type":"command","command":"cat > resumed.json; printf '%s\\n' 'Resumed model guidance.'"
        }]}]
    }}).to_string();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint");
    let output = run_on_terminal(
        command,
        &[
            "repl",
            "--plain",
            "--model",
            "haiku",
            "--settings",
            &settings,
        ],
        &format!(
            "/resume {}\nUse the saved model.\n/exit\n",
            transcript.display()
        ),
    );
    let (stdout, stderr) = text(&output);
    assert!(
        !workspace.path("unexpected-pre").exists(),
        "{stdout}\n{stderr}"
    );
    let input: Value = serde_json::from_slice(
        &std::fs::read(workspace.path("resumed.json"))
            .unwrap_or_else(|error| panic!("resume hook: {error}\n{stdout}\n{stderr}")),
    )
    .unwrap();
    assert_eq!(input["source"], "resume");
    assert_eq!(input["from_model"], "claude-haiku-5-5");
    assert_eq!(input["to_model"], "claude-sonnet-5-5");
    assert_eq!(input["requested_model"], "claude-sonnet-5-5");
    assert_eq!(input["transcript_path"], json!(transcript));
    let saved = Session::read(&transcript).unwrap();
    assert!(saved.messages.iter().flat_map(|message| &message.blocks).any(|block| {
        matches!(block, Block::ModelContext(text) if text == "<system-reminder>\nPostModelSwitch hook context:\nResumed model guidance.\n</system-reminder>")
    }), "{stdout}\n{stderr}");
}
