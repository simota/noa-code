use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;

#[test]
fn sdk_clear_rebuilds_the_prompt_from_the_current_launch() {
    use noa_code_agent::{Session, SessionConfig};

    let workspace = Workspace::new();
    let settings = json!({"hooks":{"InstructionsLoaded":[{"hooks":[
        {"type":"command","command":"cat >> loaded.jsonl"}
    ]}]}});
    let path = workspace.path("saved.jsonl");
    std::fs::write(workspace.path("CLAUDE.md"), "Current guide.").unwrap();
    drop(Session::create(&path, SessionConfig {
        cwd: workspace.0.clone(),
        provider: "anthropic".into(),
        model: "claude-sonnet-4-6".into(),
        effort: "high".into(),
        permissions: "workspace-write".into(),
        compaction: true,
        system: "Saved prefix.\n\n<project_instructions file=\"saved-guide.md\">\nSaved guide.\n</project_instructions>".into(),
        agent: None,
    }).unwrap());
    let before = std::fs::read(&path).unwrap();
    let frames = [
        "/context all",
        "/clear",
        "/context all",
        "Start the new conversation.",
    ]
    .map(|content| {
        format!(
            "{}\n",
            json!({"type":"user","message":{"role":"user","content":content}})
        )
    })
    .concat();
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
        .env("XDG_CONFIG_HOME", &workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--trust-project-instructions",
            "--setting-sources",
            "project",
            "--system-prompt",
            "Current prefix.",
            "--settings",
            &settings.to_string(),
            "--resume",
        ])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(frames.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    let (stdout, stderr) = text(&output);
    let events = stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let context_reports = events
        .iter()
        .filter(|event| event["type"] == "result" && event["local_command"] == "context")
        .map(|event| event["result"].as_str().unwrap())
        .collect::<Vec<_>>();
    let [original, cleared] = context_reports.as_slice() else {
        panic!("expected two context reports: {stdout}\n{stderr}");
    };
    assert!(original.contains("saved-guide.md"), "{original}");
    assert!(cleared.contains("CLAUDE.md"), "{cleared}");
    assert!(!cleared.contains("saved-guide.md"), "{cleared}");
    let reset = events
        .iter()
        .find(|event| event["type"] == "conversation_reset")
        .unwrap();
    let cleared = events
        .iter()
        .find(|event| event["type"] == "result" && event["local_command"] == "clear")
        .unwrap();
    assert_eq!(reset["new_conversation_id"], reset["uuid"]);
    assert_ne!(reset["new_conversation_id"], cleared["session_id"]);
    let id = cleared["session_id"].as_str().unwrap();
    let saved =
        Session::read(&workspace.path(&format!("noa-code/sessions/{id}/print.jsonl"))).unwrap();
    assert!(saved.config.system.starts_with("Current prefix."));
    assert!(saved.config.system.contains("Current guide."));
    let loaded = std::fs::read_to_string(workspace.path("loaded.jsonl")).unwrap();
    let event: Value = serde_json::from_str(loaded.trim()).unwrap();
    assert_eq!(event["session_id"], id);
    assert_eq!(
        event["file_path"],
        workspace.path("CLAUDE.md").to_str().unwrap()
    );
    assert_eq!(event["load_reason"], "session_start");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn print_clear_runs_the_command_session_start_hook_for_the_new_session() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{
        "SessionEnd":[{"matcher":"clear","hooks":[{"type":"command","command":"cat > ended.json"}]}],
        "SessionStart":[{"matcher":"^clear$","hooks":[{"type":"command","command":"cat > started.json"}]}]
    }});
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--settings",
            &settings.to_string(),
            "/reset",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let frames: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let [reset, tasks, hook_started, hook_response, init, result] = frames.as_slice() else {
        panic!("unexpected /reset frames: {stdout}");
    };
    assert_eq!(reset["type"], "conversation_reset");
    assert_eq!(tasks["subtype"], "background_tasks_changed");
    assert_eq!(hook_started["type"], "system");
    assert_eq!(hook_started["subtype"], "hook_started");
    assert_eq!(hook_started["hook_name"], "SessionStart:clear");
    assert_eq!(hook_started["hook_event"], "SessionStart");
    assert!(hook_started["hook_id"].is_string());
    assert_eq!(hook_started["session_id"], init["session_id"]);
    assert_eq!(hook_response["type"], "system");
    assert_eq!(hook_response["subtype"], "hook_response");
    assert_eq!(hook_response["hook_id"], hook_started["hook_id"]);
    assert_eq!(hook_response["hook_event"], "SessionStart");
    assert_eq!(hook_response["outcome"], "success");
    assert_eq!(hook_response["exit_code"], 0);
    assert_eq!(hook_response["session_id"], init["session_id"]);
    assert_eq!(init["subtype"], "init");
    assert_eq!(result["local_command"], "reset");
    assert_eq!(result["session_id"], init["session_id"]);
    let read_hook = |file| {
        serde_json::from_slice::<Value>(&std::fs::read(workspace.path(file)).unwrap()).unwrap()
    };
    let ended = read_hook("ended.json");
    let started = read_hook("started.json");
    assert_ne!(ended["session_id"], started["session_id"]);
    assert_eq!(started["session_id"], result["session_id"]);
    assert_eq!(started["hook_event_name"], "SessionStart");
    assert_eq!(started["source"], "clear");
    assert_eq!(started["cwd"], workspace.0.to_str().unwrap());
    assert!(started.get("model").is_none());
}

#[test]
fn print_verbose_json_clear_reports_the_new_init_and_result() {
    let output = noa_code(
        None,
        &["-p", "--output-format", "json", "--verbose", "/new"],
        "",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let frames: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    let [init, result] = frames.as_slice() else {
        panic!("unexpected /new frames: {frames:?}");
    };
    assert_eq!(init["subtype"], "init");
    assert_eq!(result["local_command"], "new");
    assert_eq!(init["session_id"], result["session_id"]);
}

#[test]
fn a_precompact_command_veto_keeps_the_saved_session_unchanged() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let path = workspace.path("saved.jsonl");
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Question".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Answer".into())],
        },
    ];
    drop(
        Session::save(
            &path,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-4-6".into(),
                effort: "high".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Fixture.".into(),
                agent: None,
            },
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let before = std::fs::read(&path).unwrap();
    let settings = json!({"hooks":{
        "PreCompact":[{"matcher":"^manual$","hooks":[{"type":"command",
            "command":"cat > pre.json; printf '%s' 'Preserve original context' >&2; exit 2"}]}],
        "PostCompact":[{"matcher":"manual","hooks":[{"type":"command","command":"touch post-ran"}]}]
    }});
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .args([
            "-p",
            "--output-format",
            "json",
            "--settings",
            &settings.to_string(),
            "--resume",
        ])
        .arg(&path)
        .arg("/compact keep the design")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["local_command"], "compact");
    assert_eq!(result["is_error"], false);
    assert_eq!(result["num_turns"], 0);
    assert!(
        result["result"]
            .as_str()
            .unwrap()
            .contains("Preserve original context")
    );
    let pre: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("pre.json")).unwrap()).unwrap();
    assert_eq!(pre["trigger"], "manual");
    assert_eq!(pre["custom_instructions"], "keep the design");
    assert_eq!(pre["transcript_path"], path.to_str().unwrap());
    assert_eq!(std::fs::read(path).unwrap(), before);
    assert!(!workspace.path("post-ran").exists());
}

#[test]
fn compacting_an_empty_print_session_returns_a_local_result() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "json",
            "/compact",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["local_command"], "compact");
    assert_eq!(result["result"], "");
    assert_eq!(result["num_turns"], 0);
}
