use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_PROMPT_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;
use std::time::Duration;

#[test]
fn sdk_get_settings_merges_selected_sources_and_masks_private_values() {
    let workspace = Workspace::new();
    workspace.init_git();
    for directory in [".claude", "config"] {
        std::fs::create_dir_all(workspace.path(directory)).unwrap();
    }
    for (path, content) in [
        (
            "config/settings.json",
            json!({"model":"sonnet","effortLevel":"medium","permissions":{"allow":["Read"]},
            "env":{"ANTHROPIC_API_KEY":"synthetic-fixture-key"},"apiKeyHelper":"synthetic-fixture-helper"}),
        ),
        (
            ".claude/settings.json",
            json!({"outputStyle":"Proactive","permissions":{"allow":["Read","Glob"]}}),
        ),
        (
            ".claude/settings.local.json",
            json!({"outputStyle":"Learning"}),
        ),
    ] {
        std::fs::write(workspace.path(path), content.to_string()).unwrap();
    }
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "user,project,local",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "low",
            "--settings",
            r#"{"outputStyle":"Concise","theme":"dark"}"#,
        ],
    );
    let result = stream.control("settings", json!({"subtype":"get_settings"}));
    assert_eq!(result["subtype"], "success", "{result}");
    let settings = &result["response"];
    let sources: Vec<_> = settings["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| &source["source"])
        .collect();
    assert_eq!(
        sources,
        [
            &json!("userSettings"),
            &json!("projectSettings"),
            &json!("localSettings"),
            &json!("flagSettings")
        ]
    );
    assert_eq!(settings["effective"]["outputStyle"], "Concise");
    assert_eq!(
        settings["effective"]["permissions"]["allow"],
        json!(["Read", "Glob"])
    );
    assert_eq!(
        settings["effective"]["env"]["ANTHROPIC_API_KEY"],
        "[redacted]"
    );
    assert_eq!(settings["effective"]["theme"], "dark");
    assert_eq!(settings["effective"]["effortLevel"], "medium");
    assert_eq!(settings["applied"]["model"], "claude-sonnet-5-5");
    assert_eq!(settings["applied"]["effort"], "low");
    assert!(!settings.to_string().contains("synthetic-fixture"));
    stream.finish();
}

#[test]
fn sdk_update_settings_persists_style_and_a_model_effort_default() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::create_dir_all(workspace.path("config")).unwrap();
    let user = workspace.path("config/settings.json");
    std::fs::write(&user, r#"{"effortLevel":"medium","modelSettings":{"claude-sonnet-5-5":{"autoCompactWindow":4096}}}"#).unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "user,local",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "low",
        ],
    );
    let change =
        |source, settings| json!({"subtype":"update_settings","source":source,"settings":settings});
    let style = stream.control(
        "style",
        change("localSettings", json!({"outputStyle":"Learning"})),
    );
    assert_eq!(style["subtype"], "success", "{style}");
    assert_eq!(style["response"], json!({}));
    let effort = stream.control(
        "effort",
        change("userSettings", json!({"effortLevel":" HIGH "})),
    );
    assert_eq!(effort["subtype"], "success", "{effort}");
    let max = stream.control("max", change("userSettings", json!({"effortLevel":"max"})));
    assert_eq!(max["subtype"], "success", "{max}");
    let bad = stream.control("bad", change("userSettings", json!({"effortLevel":"auto"})));
    assert_eq!(bad["error_code"], "invalid_effort_level");
    let mixed = stream.control(
        "bad-key",
        change(
            "localSettings",
            json!({"outputStyle":"Concise","model":"opus"}),
        ),
    );
    assert_eq!(mixed["error"], "update_settings keys not allowed: model");
    let local: Value = serde_json::from_slice(
        &std::fs::read(workspace.path(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(user).unwrap()).unwrap();
    assert_eq!(local["outputStyle"], "Learning");
    assert_eq!(saved["effortLevel"], "medium");
    assert_eq!(
        saved["modelSettings"]["claude-sonnet-5-5"],
        json!({"effortLevel":"high","autoCompactWindow":4096})
    );
    let settings = stream.control("updated", json!({"subtype":"get_settings"}));
    assert_eq!(settings["response"]["applied"]["effort"], "low");
    let initialized = stream.control("init", json!({"subtype":"initialize"}));
    assert_eq!(initialized["response"]["output_style"], "Learning");
    let model = stream.control("select", json!({"subtype":"set_model","model":"haiku"}));
    assert_eq!(model["subtype"], "success", "{model}");
    let effort = stream.control(
        "second-effort",
        change("userSettings", json!({"effortLevel":"medium"})),
    );
    assert_eq!(effort["subtype"], "success");
    let model = stream.control("current", json!({"subtype":"get_settings"}));
    assert_eq!(model["response"]["applied"]["model"], "claude-haiku-5-5");
    assert_eq!(model["response"]["applied"]["effort"], "low");
    let models = &model["response"]["effective"]["modelSettings"];
    assert_eq!(models["claude-haiku-5-5"]["effortLevel"], "medium");
    assert_eq!(models["claude-sonnet-5-5"]["effortLevel"], "high");
    stream.finish();
}

#[test]
fn sdk_update_settings_honors_disabled_sources_and_flag_precedence() {
    let workspace = Workspace::new();
    workspace.init_git();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "local",
            "--settings",
            r#"{"outputStyle":"Concise"}"#,
        ],
    );
    let rejected = stream.control("disabled", json!({"subtype":"update_settings","source":"userSettings","settings":{"effortLevel":"high"}}));
    assert_eq!(
        rejected["error"],
        "update_settings: the userSettings source is disabled for this session (--setting-sources)"
    );
    let accepted = stream.control("saved", json!({"subtype":"update_settings","source":"localSettings","settings":{"outputStyle":"Learning"}}));
    assert_eq!(accepted["subtype"], "success", "{accepted}");
    let initialized = stream.control("init", json!({"subtype":"initialize"}));
    assert_eq!(initialized["response"]["output_style"], "Concise");
    assert!(!workspace.path("config/settings.json").exists());
    let local: Value = serde_json::from_slice(
        &std::fs::read(workspace.path(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(local["outputStyle"], "Learning");
    stream.finish();
}

#[test]
fn sdk_reload_skills_reports_the_live_inventory_and_emits_changes_once() {
    let workspace = Workspace::new();
    workspace.init_git();
    let directory = workspace.path(".claude/commands");
    std::fs::create_dir_all(&directory).unwrap();
    let old = directory.join("old.md");
    let new = directory.join("new.md");
    let command = |description: &str, argument: &str| {
        format!(
            "---\ndescription: {description}\nargument-hint: '[{argument}]'\n---\nRead the fixture."
        )
    };
    std::fs::write(&old, command("Old command", "old")).unwrap();
    let session = "550e8400-e29b-41d4-a716-446655440078";
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--session-id",
            session,
            "--no-session-persistence",
            "--setting-sources",
            "project",
            "--trust-project-instructions",
        ],
    );
    let init = stream.control("init", json!({"subtype":"initialize"}));
    let old = json!({"name":"old","description":"Old command (project)","argumentHint":"[old]"});
    assert!(
        init["response"]["commands"]
            .as_array()
            .unwrap()
            .contains(&old)
    );
    std::fs::remove_file(directory.join("old.md")).unwrap();
    std::fs::write(&new, command("New command", "new")).unwrap();

    let request = |id| json!({"type":"control_request","request_id":id,"request":{"subtype":"reload_skills"}});
    stream.send(request("change"));
    let event = stream.event();
    assert_eq!(event["subtype"], "commands_changed", "{event}");
    assert_eq!(event["session_id"], session);
    assert_eq!(event["uuid"].as_str().unwrap().len(), 36);
    let command =
        json!({"name":"new","description":"New command (project)","argumentHint":"[new]"});
    let commands = event["commands"].as_array().unwrap();
    assert!(commands.contains(&command));
    assert!(!commands.contains(&old));
    assert!(
        commands
            .iter()
            .any(|command| command["name"] == "context" && command["builtin"] == true)
    );
    let response = stream.event();
    assert_eq!(response["response"]["request_id"], "change");
    assert_eq!(response["response"]["response"]["skills"], json!([command]));

    stream.send(request("unchanged"));
    assert_eq!(stream.event()["response"]["request_id"], "unchanged");
    std::fs::write(
        &new,
        "---\ndescription: Revised command\n---\nRead the fixture.",
    )
    .unwrap();
    stream.send(request("revised"));
    let event = stream.event();
    assert_eq!(event["subtype"], "commands_changed");
    assert!(event["commands"].as_array().unwrap().contains(&json!({
        "name":"new","description":"Revised command (project)","argumentHint":""
    })));
    assert_eq!(stream.event()["response"]["request_id"], "revised");
    stream.finish();
}

#[test]
fn sdk_commands_changed_reports_mcp_prompts_while_waiting_for_input() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir_all(&config).unwrap();
    let script = workspace.path("gated.sh");
    std::fs::write(
        &script,
        format!("while ! test -f discover-prompts; do sleep 0.01; done\n{MCP_PROMPT_FIXTURE}"),
    )
    .unwrap();
    std::fs::write(
        config.join(".claude.json"),
        json!({"mcpServers":{
            "fixture":{"command":"sh","args":[script]}
        }})
        .to_string(),
    )
    .unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--setting-sources", "user"],
    );
    let initial = stream.control("init", json!({"subtype":"initialize"}));
    let initial_commands = &initial["response"]["commands"];

    std::fs::write(workspace.path("discover-prompts"), "ready").unwrap();
    let change = stream.event();
    assert_eq!(change["subtype"], "commands_changed", "{change}");
    let mut expected = initial_commands.as_array().unwrap().clone();
    expected.push(json!({"name":"mcp__fixture__check.docs","description":"Check documentation","argumentHint":"<file> [focus]"}));
    assert_eq!(change["commands"], json!(expected));
    assert_eq!(
        stream.control(
            "disable",
            json!({"subtype":"mcp_toggle","serverName":"fixture","enabled":false})
        )["subtype"],
        "success",
    );
    let removed = stream.event();
    assert_eq!(removed["subtype"], "commands_changed");
    assert_eq!(&removed["commands"], initial_commands);
    assert_eq!(change["session_id"], removed["session_id"]);
    stream.finish();
}

#[test]
fn sdk_config_change_applies_approved_output_styles_without_reopening_the_session() {
    let workspace = Workspace::new();
    let project = workspace.path(".claude");
    std::fs::create_dir(&project).unwrap();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        r#"{"outputStyle":"Explanatory"}"#,
    )
    .unwrap();
    let local = project.join("settings.local.json");
    let write = |style: &str, host: &str| {
        std::fs::write(
            &local,
            json!({
                "outputStyle":style,"env":{"ANTHROPIC_BASE_URL":host}
            })
            .to_string(),
        )
        .unwrap();
    };
    write("Concise", "https://api.anthropic.com");
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--setting-sources",
            "user,project,local",
        ],
    );
    let initial = stream.control(
        "init",
        json!({
            "subtype":"initialize","hooks":{"ConfigChange":[
                {"matcher":"^local_settings$","hookCallbackIds":["style-change"]}
            ]}
        }),
    );
    assert_eq!(initial["response"]["output_style"], "Concise");
    let decide = |stream: &mut PrintStream, block: bool| {
        let callback = stream.event();
        assert_eq!(callback["type"], "control_request");
        assert_eq!(callback["request"]["callback_id"], "style-change");
        assert_eq!(callback["request"]["input"]["file_path"], json!(local));
        stream.send(json!({"type":"control_response","response":{
            "subtype":"success","request_id":callback["request_id"],
            "response":if block {json!({"decision":"block"})} else {json!({})}
        }}));
    };
    let run = |stream: &mut PrintStream, text: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":text}}));
        let init = stream.event();
        assert_eq!(init["subtype"], "init", "{init}");
        let result = stream.until("result");
        assert_eq!(result["is_error"], false);
        (init, result)
    };
    write("Learning", "https://discarded.invalid");
    decide(&mut stream, true);
    let raw = stream.control("on-disk", json!({"subtype":"get_settings"}));
    assert_eq!(raw["response"]["effective"]["outputStyle"], "Learning");
    let (blocked, _) = run(&mut stream, "/output-style");
    assert_eq!(blocked["output_style"], "Concise");

    let (selected, report) = run(&mut stream, "/output-style proactive");
    assert_eq!(selected["output_style"], "Proactive");
    assert_eq!(selected["served_by_anthropic"], true);
    assert_eq!(report["result"], "Output style set to Proactive");
    let saved: Value = serde_json::from_slice(&std::fs::read(&local).unwrap()).unwrap();
    assert_eq!(saved["outputStyle"], "Proactive");

    write("Learning", "https://api.anthropic.com");
    decide(&mut stream, false);
    for attempt in 0..20 {
        let refreshed = stream.control(
            &format!("refresh-{attempt}"),
            json!({"subtype":"initialize"}),
        );
        if refreshed["response"]["output_style"] == "Learning" {
            break;
        }
        assert!(attempt < 19, "{refreshed}");
        std::thread::sleep(Duration::from_millis(15));
    }
    let (allowed, report) = run(&mut stream, "/output-style");
    assert_eq!(allowed["output_style"], "Learning");
    assert_eq!(allowed["session_id"], blocked["session_id"]);
    assert!(
        report["result"]
            .as_str()
            .unwrap()
            .contains("Learning (current)")
    );
    stream.finish();
}

#[test]
fn sdk_reload_output_styles_refreshes_local_files_and_current_metadata() {
    let workspace = Workspace::new();
    workspace.init_git();
    let config = workspace.path("config");
    let styles = config.join("output-styles");
    std::fs::create_dir_all(&styles).unwrap();
    let settings = config.join("settings.json");
    std::fs::write(&settings, r#"{"outputStyle":"Original"}"#).unwrap();
    let old = styles.join("old.md");
    std::fs::write(&old, "---\nname: Original\n---\nUse the original fixture.").unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &["--no-session-persistence", "--setting-sources", "user"],
    );
    let init = stream.control("initial", json!({"subtype":"initialize"}));
    assert_eq!(init["response"]["output_style"], "Original");
    std::fs::remove_file(old).unwrap();
    std::fs::write(
        styles.join("new.md"),
        "---\nname: Replacement\ndescription: Updated fixture\n---\nUse the updated fixture.",
    )
    .unwrap();
    let reloaded = stream.control("reload", json!({"subtype":"reload_output_styles"}));
    assert_eq!(reloaded["subtype"], "success", "{reloaded}");
    assert_eq!(
        reloaded["response"]["available_output_styles"],
        json!([
            "default",
            "Proactive",
            "Concise",
            "Explanatory",
            "Learning",
            "Replacement"
        ])
    );
    let refreshed = stream.control("refreshed", json!({"subtype":"initialize"}));
    assert_eq!(refreshed["response"]["output_style"], "Original");
    assert_eq!(
        refreshed["response"]["available_output_styles"],
        reloaded["response"]["available_output_styles"]
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"/output-style"}}));
    let listing = stream.until("result");
    assert!(
        listing["result"]
            .as_str()
            .unwrap()
            .contains("Replacement: Updated fixture")
    );
    assert_eq!(
        std::fs::read_to_string(settings).unwrap(),
        r#"{"outputStyle":"Original"}"#
    );
    stream.finish();
}

#[test]
fn sdk_output_style_selection_updates_metadata_and_persists_without_a_model_turn() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let project = workspace.path("project");
    std::fs::create_dir_all(config.join("output-styles")).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        config.join("output-styles/project-summary.md"),
        "---\nname: Project Summary\n---\nUse one paragraph.",
    )
    .unwrap();
    std::fs::write(
        config.join("settings.json"),
        r#"{"outputStyle":"Project Summary"}"#,
    )
    .unwrap();
    let frames = [
        json!({"type":"control_request","request_id":"before","request":{"subtype":"initialize"}}),
        json!({"type":"user","message":{"role":"user","content":"/output-style coNCise"}}),
        json!({"type":"control_request","request_id":"after","request":{"subtype":"initialize"}}),
        json!({"type":"user","message":{"role":"user","content":"/config outputStyle=Learning"}}),
        json!({"type":"user","message":{"role":"user","content":"/output-style"}}),
    ];
    let mut child = noa_code_command(None, None)
        .current_dir(&project)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", workspace.path("registry"))
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture URL")
        .args([
            "-p",
            "--no-session-persistence",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for frame in frames {
        writeln!(stdin, "{frame}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let records: Vec<Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let initialized = |id| {
        &records
            .iter()
            .find(|record| record["response"]["request_id"] == id)
            .unwrap()["response"]["response"]
    };
    assert_eq!(initialized("before")["output_style"], "Project Summary");
    assert_eq!(initialized("after")["output_style"], "Concise");
    assert!(
        initialized("before")["available_output_styles"]
            .as_array()
            .unwrap()
            .contains(&json!("Learning"))
    );
    let results: Vec<_> = records
        .iter()
        .filter(|record| record["type"] == "result")
        .collect();
    assert_eq!(results.len(), 3);
    assert!(
        results[2]["result"]
            .as_str()
            .unwrap()
            .contains("Learning (current)")
    );
    let local: Value = serde_json::from_slice(
        &std::fs::read(project.join(".claude/settings.local.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(local["outputStyle"], "Learning");
}
