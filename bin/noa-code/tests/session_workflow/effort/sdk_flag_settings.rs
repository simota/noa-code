use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn sdk_apply_flag_settings_updates_model_effort_and_the_flag_layer_without_saving() {
    let workspace = Workspace::new();
    let user = workspace.path("config/settings.json");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    let saved = r#"{"model":"sonnet","effortLevel":"low"}"#;
    std::fs::write(&user, saved).unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "user",
            "--effort",
            "low",
            "--settings",
            r#"{"outputStyle":"Learning","theme":"dark"}"#,
        ],
    );
    let patch = |settings| json!({"subtype":"apply_flag_settings","settings":settings});
    let response = stream.control(
        "apply",
        patch(json!({"model":"haiku","effortLevel":"high","outputStyle":"Concise"})),
    );
    assert_eq!(response["subtype"], "success", "{response}");
    let applied = stream.control("get", json!({"subtype":"get_settings"}));
    assert_eq!(
        applied["response"]["applied"],
        json!({"model":"claude-haiku-5-5","effort":"high"})
    );
    assert_eq!(
        applied["response"]["sources"][1]["settings"],
        json!({"model":"haiku","effortLevel":"high","outputStyle":"Concise","theme":"dark"})
    );
    let active = stream.control("init", json!({"subtype":"initialize"}));
    assert_eq!(active["response"]["output_style"], "Learning");

    let bad = stream.control(
        "bad-atomic",
        patch(json!({"model":32,"effortLevel":"max","theme":"light"})),
    );
    assert_eq!(bad["subtype"], "error");
    let unchanged = stream.control("unchanged", json!({"subtype":"get_settings"}));
    assert_eq!(unchanged["response"], applied["response"]);

    let invalid_fast_mode = stream.control(
        "fast-mode",
        patch(json!({"fastMode":"on","model":"sonnet"})),
    );
    assert_eq!(invalid_fast_mode["subtype"], "error");
    let unchanged = stream.control("still-unchanged", json!({"subtype":"get_settings"}));
    assert_eq!(unchanged["response"], applied["response"]);

    let ignored = stream.control("bad-effort", patch(json!({"effortLevel":" HIGH "})));
    assert_eq!(ignored["subtype"], "success");
    let retained = stream.control("retained", json!({"subtype":"get_settings"}));
    assert_eq!(
        retained["response"]["applied"],
        applied["response"]["applied"]
    );
    assert_eq!(
        retained["response"]["sources"][1]["settings"]["effortLevel"],
        Value::Null
    );

    let cleared = stream.control(
        "clear",
        patch(json!({"model":null,"effortLevel":null,"outputStyle":null})),
    );
    assert_eq!(cleared["subtype"], "success");
    let reset = stream.control("reset", json!({"subtype":"get_settings"}));
    assert_eq!(
        reset["response"]["applied"],
        json!({"model":"claude-opus-5-5","effort":"medium"})
    );
    assert_eq!(
        reset["response"]["sources"][1]["settings"],
        json!({"outputStyle":"Learning","theme":"dark"})
    );
    assert_eq!(std::fs::read_to_string(user).unwrap(), saved);
    assert!(!workspace.path(".claude/settings.local.json").exists());
    stream.finish();
}

#[test]
fn sdk_apply_flag_fast_mode_updates_and_restores_the_launch_setting() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--settings",
            r#"{"fastMode":false}"#,
        ],
    );
    let patch = |fast| json!({"subtype":"apply_flag_settings","settings":{"fastMode":fast}});
    let get = json!({"subtype":"get_settings"});
    let flag = |settings: &Value| {
        settings["response"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .find(|source| source["source"] == "flagSettings")
            .and_then(|source| source["settings"]["fastMode"].as_bool())
    };
    let enabled = stream.control("enable", patch(json!(true)));
    assert_eq!(enabled["subtype"], "success", "{enabled}");
    let settings = stream.control("enabled-settings", get.clone());
    assert_eq!(flag(&settings), Some(true), "{settings}");
    assert_eq!(settings["response"]["applied"]["model"], "claude-opus-5-5");
    let initialized = stream.control("enabled-init", json!({"subtype":"initialize"}));
    assert_eq!(initialized["response"]["fast_mode_state"], "on");

    let command = |text| json!({"type":"user","message":{"role":"user","content":text}});
    stream.send(command("/fast off"));
    let stopped = stream.until("result");
    assert_eq!(stopped["result"], "Fast mode OFF (this session only)");
    assert_eq!(stopped["fast_mode_state"], "off");
    assert_eq!(stopped["fast_mode_disabled_reason"], "sdk_opt_in_required");
    let settings = stream.control("stopped-settings", get.clone());
    assert_eq!(flag(&settings), Some(false), "{settings}");
    stream.send(command("/fast on"));
    assert_eq!(
        stream.until("result")["result"],
        "Fast mode unavailable: Fast mode is not available in the Agent SDK"
    );

    let enabled = stream.control("reenable", patch(json!(true)));
    assert_eq!(enabled["subtype"], "success", "{enabled}");
    let cleared = stream.control("clear", patch(Value::Null));
    assert_eq!(cleared["subtype"], "success", "{cleared}");
    let settings = stream.control("restored-settings", get);
    assert_eq!(flag(&settings), Some(false), "{settings}");
    assert!(!workspace.path("config/settings.json").exists());
    stream.finish();
}

#[test]
fn sdk_apply_flag_fast_mode_is_reported_during_a_pending_prompt_hook() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence"]);
    let initialized = stream.control(
        "init",
        json!({"subtype":"initialize","hooks":{
            "UserPromptSubmit":[{"hookCallbackIds":["wait"]}]
        }}),
    );
    assert_eq!(initialized["response"]["fast_mode_state"], "off");
    stream.send(json!({"type":"user","message":{"role":"user","content":"Hold this turn."}}));
    let hook = stream.until("control_request");
    assert_eq!(hook["request"]["subtype"], "hook_callback");
    let enabled = stream.control(
        "enable",
        json!({
            "subtype":"apply_flag_settings","settings":{"fastMode":true}
        }),
    );
    assert_eq!(enabled["subtype"], "success", "{enabled}");
    stream.send(json!({"type":"control_response","response":{
        "subtype":"success","request_id":hook["request_id"],
        "response":{"continue":false,"stopReason":"fixture stop"}
    }}));
    let result = stream.until("result");
    assert_eq!(result["num_turns"], 0);
    assert_eq!(result["fast_mode_state"], "on");
    assert!(result.get("fast_mode_disabled_reason").is_none());
    stream.finish();
}

#[test]
fn sdk_apply_flag_settings_preserves_environment_effort_on_clear() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline_with_env(
        &workspace,
        &["--no-session-persistence", "--model", "claude-sonnet-5-5"],
        &[("CLAUDE_CODE_EFFORT_LEVEL", "low")],
    );
    for (id, level) in [("override", json!("high")), ("clear", Value::Null)] {
        let result = stream.control(
            id,
            json!({"subtype":"apply_flag_settings","settings":{"effortLevel":level}}),
        );
        assert_eq!(result["subtype"], "success");
        let current = stream.control("get", json!({"subtype":"get_settings"}));
        assert_eq!(current["response"]["applied"]["effort"], "low");
    }
    stream.finish();
}

#[test]
fn sdk_apply_flag_permissions_replaces_only_the_live_rules_and_restores_launch_rules() {
    let workspace = Workspace::new();
    for name in ["baseline", "first", "second"] {
        std::fs::write(
            workspace.path(&format!("{name}.txt")),
            format!("{name} fixture"),
        )
        .unwrap();
    }
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--settings",
            r#"{"permissions":{"deny":["Read(./baseline.txt)"]}}"#,
        ],
    );
    let read = |stream: &mut PrintStream, name: &str| {
        stream.control(
            name,
            json!({"subtype":"read_file","path":format!("{name}.txt")}),
        )
    };
    let patch = |stream: &mut PrintStream, id: &str, permissions: Value| {
        stream.control(
            id,
            json!({"subtype":"apply_flag_settings","settings":{"permissions":permissions}}),
        )
    };
    assert_eq!(read(&mut stream, "baseline")["subtype"], "error");
    assert_eq!(
        read(&mut stream, "first")["response"]["contents"],
        "first fixture"
    );
    let first = patch(
        &mut stream,
        "deny-first",
        json!({"deny":["Read(./first.txt)"]}),
    );
    assert_eq!(first["subtype"], "success", "{first}");
    assert_eq!(read(&mut stream, "baseline")["subtype"], "error");
    assert_eq!(read(&mut stream, "first")["subtype"], "error");
    let settings = stream.control("get", json!({"subtype":"get_settings"}));
    assert_eq!(
        settings["response"]["effective"]["permissions"]["deny"],
        json!(["Read([redacted])", "Read([redacted])"])
    );

    let invalid = patch(&mut stream, "invalid", json!({"deny":"Read(./second.txt)"}));
    assert_eq!(invalid["subtype"], "error");
    assert_eq!(read(&mut stream, "first")["subtype"], "error");
    let second = patch(
        &mut stream,
        "deny-second",
        json!({"deny":["Read(./second.txt)"]}),
    );
    assert_eq!(second["subtype"], "success");
    assert_eq!(
        read(&mut stream, "first")["response"]["contents"],
        "first fixture"
    );
    assert_eq!(read(&mut stream, "second")["subtype"], "error");
    let cleared = patch(&mut stream, "clear", Value::Null);
    assert_eq!(cleared["subtype"], "success");
    assert_eq!(
        read(&mut stream, "second")["response"]["contents"],
        "second fixture"
    );
    assert_eq!(read(&mut stream, "baseline")["subtype"], "error");
    stream.finish();
}
