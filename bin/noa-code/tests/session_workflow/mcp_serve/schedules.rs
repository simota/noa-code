use crate::support::mcp_fixtures::mcp_stdio_initialized_command;
use crate::support::mcp_fixtures::mcp_stdio_request;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn mcp_serve_registers_lists_and_cancels_session_and_project_schedules() {
    let workspace = Workspace::new();
    let linked = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    workspace.git(&["worktree", "add", "--detach", linked.0.to_str().unwrap()]);
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let list = mcp_stdio_request(&mut stream, json!("tools"), "tools/list", json!({}));
    for name in ["CronCreate", "CronList", "CronDelete"] {
        assert!(
            list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == name),
            "{name} is missing from tools/list"
        );
    }
    for (index, (name, arguments)) in [
        (
            "CronCreate",
            json!({"cron":"0 4 * * *","prompt":"Invalid flag","recurring":null}),
        ),
        (
            "CronCreate",
            json!({"cron":"0 4 * * *","prompt":"Unknown argument","durable":true,"extra":true}),
        ),
        ("CronList", json!({"extra":true})),
        ("CronDelete", json!({"id":3})),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = mcp_stdio_request(
            &mut stream,
            json!(format!("invalid-{index}")),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        assert_eq!(reply["result"]["isError"], true, "{reply}");
    }
    assert!(!workspace.path(".claude/scheduled_tasks.json").exists());

    let mut index = 0;
    let mut call = |stream: &mut PrintStream, name: &str, arguments: Value| {
        index += 1;
        let reply = mcp_stdio_request(
            stream,
            json!(index),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        assert!(reply["result"]["isError"].is_null(), "{reply}");
        serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let session = call(
        &mut stream,
        "CronCreate",
        json!({"cron":"*/5 * * * *","prompt":"Inspect the fixture each five minutes"}),
    );
    assert_eq!(session["durable"], false);
    assert_eq!(session["humanSchedule"], "Every 5 minutes");
    assert_eq!(session["maxAgeMs"], 2_592_000_000u64);
    assert!(session["nextFireAt"].as_i64().unwrap() > 0);

    call(
        &mut stream,
        "ScheduleWakeup",
        json!({"delaySeconds":360,"reason":"Fixture check","prompt":"Continue from the linked worktree"}),
    );
    let jobs = call(&mut stream, "CronList", json!({}));
    let wakeup_id = jobs["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["prompt"] == "Continue from the linked worktree")
        .unwrap()["id"]
        .clone();
    assert_eq!(
        call(&mut stream, "EnterWorktree", json!({"path":linked.0}))["worktreePath"],
        json!(linked.0)
    );
    assert_eq!(
        call(&mut stream, "CronDelete", json!({"id":wakeup_id})),
        json!({"id":wakeup_id,"endedLoopWakeup":true}),
    );
    let durable = call(
        &mut stream,
        "CronCreate",
        json!({"cron":"0 4 * * *","prompt":"Inspect the daily fixture","durable":"true","recurring":"false"}),
    );
    assert_eq!(durable["durable"], true);
    assert_eq!(durable["recurring"], false);
    assert_eq!(durable["humanSchedule"], "Every day at 4:00 AM");
    assert_eq!(
        call(&mut stream, "CronList", json!({}))["jobs"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(workspace.path(".claude/scheduled_tasks.json").is_file());
    assert!(!linked.path(".claude/scheduled_tasks.json").exists());
    assert_eq!(
        call(&mut stream, "ExitWorktree", json!({"action":"keep"}))["restoredCwd"],
        json!(workspace.0)
    );
    assert_eq!(
        call(&mut stream, "CronDelete", json!({"id":session["id"]})),
        json!({"id":session["id"]})
    );
    stream.finish();

    std::fs::create_dir_all(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"env":{"CLAUDE_CODE_DISABLE_CRON":"1"}}"#,
    )
    .unwrap();
    let mut restarted = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let list = mcp_stdio_request(&mut restarted, json!("tools"), "tools/list", json!({}));
    assert!(!list.to_string().contains("CronCreate"), "{list}");
    let jobs = call(&mut restarted, "CronList", json!({}))["jobs"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["id"], durable["id"]);
    assert_eq!(jobs[0]["prompt"], "Inspect the daily fixture");
    assert!(jobs[0].get("nextFireAt").is_none(), "{jobs:?}");
    call(
        &mut restarted,
        "ScheduleWakeup",
        json!({"delaySeconds":90,"reason":"Fixture","prompt":"Paused wakeup"}),
    );
    let listing = call(&mut restarted, "CronList", json!({}));
    let jobs = listing["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["id"], durable["id"]);
    assert_eq!(jobs[1]["prompt"], "Paused wakeup");
    assert!(jobs[1].get("nextFireAt").is_none(), "{jobs:?}");
    assert_eq!(
        call(&mut restarted, "ScheduleWakeup", json!({"stop":true}))["cancelledWakeups"],
        1,
    );
    assert_eq!(
        call(&mut restarted, "CronDelete", json!({"id":durable["id"]})),
        json!({"id":durable["id"]})
    );
    let list = mcp_stdio_request(&mut restarted, json!("tools"), "tools/list", json!({}));
    assert!(!list.to_string().contains("Cron"), "{list}");
    restarted.finish();
}

#[test]
fn mcp_serve_enforces_cron_permissions_and_restricted_mode() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"ask":["CronCreate","ScheduleWakeup"],"deny":["CronDelete"]}}"#,
    )
    .unwrap();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let catalog = mcp_stdio_request(&mut stream, json!(2), "tools/list", json!({}));
    assert!(catalog.to_string().contains("CronCreate"), "{catalog}");
    assert!(!catalog.to_string().contains("CronDelete"), "{catalog}");
    let requested = mcp_stdio_request(
        &mut stream,
        json!(3),
        "tools/call",
        json!({"name":"CronCreate","arguments":{"cron":"*/5 * * * *","prompt":"Inspect the fixture","durable":true}}),
    );
    assert_eq!(requested["result"]["isError"], true, "{requested}");
    let wakeup = mcp_stdio_request(
        &mut stream,
        json!(4),
        "tools/call",
        json!({"name":"ScheduleWakeup","arguments":{"delaySeconds":60,"reason":"Fixture","prompt":"Pending"}}),
    );
    assert_eq!(wakeup["result"]["isError"], true, "{wakeup}");
    let jobs = mcp_stdio_request(
        &mut stream,
        json!(5),
        "tools/call",
        json!({"name":"CronList","arguments":{}}),
    );
    assert_eq!(jobs["result"]["content"][0]["text"], r#"{"jobs":[]}"#);
    assert!(!workspace.path(".claude/scheduled_tasks.json").exists());
    stream.finish();

    let mut restricted =
        mcp_stdio_initialized_command(&workspace, "2025-06-18", &["--restricted"], None);
    let catalog = mcp_stdio_request(&mut restricted, json!(2), "tools/list", json!({}));
    assert!(!catalog.to_string().contains("Cron"), "{catalog}");
    assert!(!catalog.to_string().contains("ScheduleWakeup"), "{catalog}");
    restricted.finish();
}

#[test]
fn mcp_serve_replaces_a_pending_wakeup_and_stops_without_touching_cron_tasks() {
    let workspace = Workspace::new();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let tools = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    let tool = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "ScheduleWakeup")
        .unwrap();
    assert_eq!(tool["shouldDefer"], false);
    assert_eq!(
        tool["inputSchema"]["properties"]["delaySeconds"]["type"],
        "number"
    );
    let mut index = 1;
    let mut call = |stream: &mut PrintStream, name: &str, arguments: Value| {
        index += 1;
        mcp_stdio_request(
            stream,
            json!(index),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        )
    };
    let payload = |reply: Value| {
        assert!(reply["result"]["isError"].is_null(), "{reply}");
        serde_json::from_str::<Value>(reply["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()
    };
    let stopped = |count| {
        json!({
            "scheduledFor":0,"clampedDelaySeconds":0,"wasClamped":false,"stopped":true,"cancelledWakeups":count,
        })
    };
    assert_eq!(
        payload(call(&mut stream, "ScheduleWakeup", json!({"stop":true}))),
        stopped(0),
    );
    let cron = payload(call(
        &mut stream,
        "CronCreate",
        json!({"cron":"7 4 * * *","prompt":"Fixture cron"}),
    ));
    let scheduled = payload(call(
        &mut stream,
        "ScheduleWakeup",
        json!({"delaySeconds":" +061.5 ","reason":"","prompt":"First check"}),
    ));
    assert_eq!(scheduled["clampedDelaySeconds"], 62);
    assert_eq!(scheduled["wasClamped"], false);
    let deadline = scheduled["scheduledFor"].as_i64().unwrap();
    assert!(deadline > 0);
    assert_eq!(deadline % 60_000, 0);
    let jobs = payload(call(&mut stream, "CronList", json!({})));
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2);
    let original = &jobs["jobs"][1];
    assert_eq!(original["prompt"], "First check");
    assert_eq!(original["durable"], false);
    assert!(original.get("recurring").is_none());
    assert!(original["cron"].as_str().unwrap().ends_with(" * * *"));
    assert!(original["nextFireAt"].as_f64().unwrap() <= deadline as f64);

    for (args, expected) in [
        (json!({}), "`delaySeconds` and `reason` are required"),
        (
            json!({"delaySeconds":60,"reason":"Fixture"}),
            "`prompt` is required",
        ),
        (
            json!({"delaySeconds":"1e2","reason":"Fixture","prompt":"Invalid"}),
            "number",
        ),
        (json!({"stop":"true"}), "boolean"),
        (json!({"stop":true,"unknown":1}), "unknown"),
    ] {
        let reply = call(&mut stream, "ScheduleWakeup", args);
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{reply}"
        );
    }
    let still_pending = payload(call(&mut stream, "CronList", json!({})));
    assert_eq!(still_pending["jobs"][1]["id"], original["id"]);
    let replacement = payload(call(
        &mut stream,
        "ScheduleWakeup",
        json!({"delaySeconds":5000,"reason":"Fixture","prompt":"Second check","noop":true}),
    ));
    assert_eq!(replacement["clampedDelaySeconds"], 3600);
    assert_eq!(replacement["wasClamped"], true);
    let jobs = payload(call(&mut stream, "CronList", json!({})));
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(jobs["jobs"][1]["prompt"], "Second check");
    assert_ne!(jobs["jobs"][1]["id"], original["id"]);
    assert_eq!(
        payload(call(&mut stream, "ScheduleWakeup", json!({"stop":true}))),
        stopped(1)
    );
    let jobs = payload(call(&mut stream, "CronList", json!({})));
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(jobs["jobs"][0]["id"], cron["id"]);
    assert!(!workspace.path(".claude/scheduled_tasks.json").exists());
    stream.finish();

    std::fs::create_dir_all(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"env":{"CLAUDE_CODE_DISABLE_CRON":"1"}}"#,
    )
    .unwrap();
    let mut disabled = mcp_stdio_initialized_command(&workspace, "2025-06-18", &[], None);
    let scheduled = payload(call(
        &mut disabled,
        "ScheduleWakeup",
        json!({"delaySeconds":60,"reason":"","prompt":"Third check"}),
    ));
    assert_eq!(scheduled["clampedDelaySeconds"], 60);
    let reply = call(&mut disabled, "CronList", json!({}));
    assert_eq!(reply["error"]["code"], -32602);
    assert_eq!(
        payload(call(&mut disabled, "ScheduleWakeup", json!({"stop":true}))),
        stopped(1)
    );
    disabled.finish();
}
