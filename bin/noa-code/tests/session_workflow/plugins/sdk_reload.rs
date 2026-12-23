use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::mcp_fixtures::MCP_STDIO_FIXTURE;
use crate::support::print_stream::PrintStream;
use crate::support::replies::bash_batch;
use crate::support::replies::reply;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};
use std::process::Stdio;

#[test]
fn plugin_bins_follow_the_user_path_in_print_bash() {
    let workspace = Workspace::new();
    let plugin = workspace.path("plugin's folder");
    let user_bin = workspace.path("user-bin");
    let environment = workspace.path("shell-startup");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"bundled"}"#,
    )
    .unwrap();
    for (path, output) in [
        (plugin.join("bin/noa-bundled-command"), "bundled-command"),
        (plugin.join("bin/noa-shared-command"), "plugin-shadow"),
        (user_bin.join("noa-shared-command"), "user-command"),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        noa_code_tools::subprocess::write_executable(
            &path,
            format!("#!/bin/sh\nprintf '%s\\n' {output}\n"),
        )
        .unwrap();
    }
    std::fs::write(
        &environment,
        format!("export PATH=\"{}:$PATH\"\nreturn 0\n", user_bin.display()),
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        bash_batch(&[("bundled", "noa-bundled-command; noa-shared-command")]),
        reply("Command check complete.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_ENV_FILE", environment)
        .args([
            "-p",
            "--tools=Bash",
            "--permission-mode",
            "bypassPermissions",
        ])
        .arg("--plugin-dir")
        .arg(&plugin)
        .arg("Run the two fixture commands.")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let requests = server.requests();
    assert_eq!(
        requests[1]["messages"][2]["content"][0]["content"],
        "exit: 0\nbundled-command\nuser-command\n"
    );
}

#[test]
fn sdk_reload_plugins_updates_the_bash_plugin_path() {
    let workspace = Workspace::new();
    let plugin = workspace.path("enabled-plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir(plugin.join("bin")).unwrap();
    let manifest = plugin.join(".claude-plugin/plugin.json");
    std::fs::write(&manifest, r#"{"name":"live-bins"}"#).unwrap();
    let program = plugin.join("bin/noa-live-plugin-command");
    noa_code_tools::subprocess::write_executable(
        &program,
        "#!/bin/sh\nprintf 'live-plugin-path\\n'\n",
    )
    .unwrap();
    let command = "if command -v noa-live-plugin-command >/dev/null; then noa-live-plugin-command; else printf 'no-plugin-path\\n'; fi";
    let server = FakeAnthropic::serving(vec![
        bash_batch(&[("before", command)]),
        reply("Checked before reload.", "end_turn"),
        bash_batch(&[("after", command)]),
        reply("Checked after reload.", "end_turn"),
        bash_batch(&[("disabled", command)]),
        reply("Checked after disabling.", "end_turn"),
    ]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--tools=Bash",
            "--permission-mode",
            "bypassPermissions",
            "--no-session-persistence",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ],
    );
    let turn = |stream: &mut PrintStream, prompt, expected| {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        let result = stream.until("result");
        assert_eq!(result["result"], expected, "{result}");
    };
    turn(
        &mut stream,
        "Check before adding the plugin.",
        "Checked before reload.",
    );
    let added = stream.control(
        "add-bins",
        json!({"subtype":"reload_plugins","add_plugins":[{"type":"local","path":plugin}]}),
    );
    assert_eq!(added["response"]["plugins"][0]["name"], "live-bins");
    turn(
        &mut stream,
        "Check the enabled plugin.",
        "Checked after reload.",
    );
    std::fs::write(&manifest, r#"{"name":"live-bins","defaultEnabled":false}"#).unwrap();
    let removed = stream.control("disable-bins", json!({"subtype":"reload_plugins"}));
    assert_eq!(removed["response"]["plugins"], json!([]));
    turn(
        &mut stream,
        "Check after disabling the plugin.",
        "Checked after disabling.",
    );
    stream.finish();

    let requests = server.requests();
    let results: Vec<_> = [1, 3, 5]
        .iter()
        .map(|index| {
            requests[*index]["messages"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()["content"][0]["content"]
                .clone()
        })
        .collect();
    assert_eq!(
        results,
        [
            json!("exit: 0\nno-plugin-path\n"),
            json!("exit: 0\nlive-plugin-path\n"),
            json!("exit: 0\nno-plugin-path\n")
        ]
    );
}

#[test]
fn sdk_reload_plugins_adds_local_folders_and_reports_the_live_catalog() {
    let workspace = Workspace::new();
    let plugin = workspace.path("added");
    let skipped = workspace.path("skipped");
    let missing = workspace.path("missing");
    for (root, name) in [(&plugin, "added"), (&skipped, "skipped")] {
        for dir in [".claude-plugin", "commands", "agents"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(
            root.join(".claude-plugin/plugin.json"),
            json!({"name":name,"version":"1.0.0","mcpServers":{"docs":{
                "command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/stdio.sh"]
            }},"hooks":{"UserPromptExpansion":[{"matcher":"^added:check$","hooks":[
                {"type":"command","command":"cat > invoked.json; exit 2"}
            ]}]}})
            .to_string(),
        )
        .unwrap();
        std::fs::write(root.join("stdio.sh"), MCP_STDIO_FIXTURE).unwrap();
        std::fs::write(
            root.join("commands/check.md"),
            "---\ndescription: Check fixtures\nargument-hint: '[item]'\n---\nCheck $ARGUMENTS.",
        )
        .unwrap();
        std::fs::write(
            root.join("agents/audit.md"),
            "---\nname: audit\ndescription: Audit fixtures\nmodel: haiku\n---\nAudit it.",
        )
        .unwrap();
    }
    std::fs::write(skipped.join(".mcp.json"), "invalid json").unwrap();
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence"]);
    let added = json!({"type":"local","path":plugin});
    let invalid = stream.control(
        "invalid",
        json!({"subtype":"reload_plugins","add_plugins":[added,{"type":"local","path":"relative"}]}),
    );
    assert_eq!(invalid["subtype"], "error");
    assert_eq!(
        invalid["error"],
        r#"reload_plugins add_plugins must be a list of { type: "local", path } entries with absolute paths"#,
    );
    let empty = stream.control("empty", json!({"subtype":"reload_plugins"}));
    assert_eq!(empty["subtype"], "success");
    assert_eq!(empty["response"]["plugins"], json!([]));

    let result = stream.control(
        "add",
        json!({"subtype":"reload_plugins","hold_on_cache_impact":true,"add_plugins":[
            added, {"type":"local","path":skipped,"skipMcpDiscovery":true},
            {"type":"local","path":missing}
        ]}),
    );
    assert_eq!(result["subtype"], "success", "{result}");
    let result = &result["response"];
    assert_eq!(result["error_count"], 1);
    assert_eq!(result["held"], false);
    assert_eq!(result["cache_impact"], Value::Null);
    assert_eq!(
        result["plugins"],
        json!([
            {"name":"added","path":plugin,"source":"added@inline","version":"1.0.0"},
            {"name":"skipped","path":skipped,"source":"skipped@inline","version":"1.0.0"}
        ])
    );
    assert!(result["commands"].as_array().unwrap().contains(&json!({
        "name":"added:check","description":"(added) Check fixtures","argumentHint":"[item]"
    })));
    assert!(result["agents"].as_array().unwrap().contains(&json!({
        "name":"added:audit","description":"Audit fixtures","model":"haiku"
    })));
    assert_eq!(result["mcpServers"].as_array().unwrap().len(), 1);
    assert_eq!(result["mcpServers"][0]["name"], "plugin:added:docs");
    assert_eq!(result["mcpServers"][0]["status"], "connected");

    stream.send(json!({"type":"user","message":{"role":"user","content":"/added:check fixture"}}));
    assert_eq!(stream.until("result")["num_turns"], 0);
    let invoked: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("invoked.json")).unwrap()).unwrap();
    assert_eq!(invoked["command_name"], "added:check");

    std::fs::create_dir_all(missing.join(".claude-plugin")).unwrap();
    std::fs::write(
        missing.join(".claude-plugin/plugin.json"),
        r#"{"name":"found"}"#,
    )
    .unwrap();
    std::fs::remove_file(plugin.join("commands/check.md")).unwrap();
    let next = stream.control(
        "next",
        json!({"subtype":"reload_plugins","add_plugins":[added]}),
    );
    assert_eq!(next["response"]["error_count"], 0);
    assert_eq!(next["response"]["plugins"][2]["name"], "found");
    assert_eq!(next["response"]["mcpServers"], result["mcpServers"]);
    assert!(
        !next["response"]["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "added:check")
    );
    stream.finish();
}

#[test]
fn sdk_reload_plugins_holds_cache_changes_and_added_folders_until_retried() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let transcript = workspace.path("earlier.jsonl");
    Session::save(
        &transcript,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-haiku-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Fixture".into(),
            agent: None,
        },
        &[
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Earlier request".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Earlier answer".into())],
            },
        ],
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    let plugin = workspace.path("extra");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    let manifest = plugin.join(".claude-plugin/plugin.json");
    std::fs::write(
        &manifest,
        json!({
            "name":"extra",
            "mcpServers":{"docs":{"command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/stdio.sh"]}},
            "lspServers":{"test":{"command":"unused","extensionToLanguage":{".rs":"rust"}}}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(plugin.join("stdio.sh"), MCP_STDIO_FIXTURE).unwrap();
    let mut stream = PrintStream::offline(&workspace, &["--resume", transcript.to_str().unwrap()]);
    let added = json!({"type":"local","path":plugin});
    let held = stream.control(
        "held",
        json!({"subtype":"reload_plugins","hold_on_cache_impact":true,"add_plugins":[added]}),
    );
    let held = &held["response"];
    assert_eq!(held["held"], true, "{held}");
    assert_eq!(held["plugins"], json!([]));
    assert_eq!(held["mcpServers"], json!([]));
    assert_eq!(
        held["cache_impact"],
        json!({"mcp_servers_added":["plugin:extra:docs"],"mcp_servers_removed":[],"lsp_tool_change":"adds"})
    );

    let empty = stream.control("empty", json!({"subtype":"reload_plugins"}));
    assert_eq!(empty["response"]["plugins"], json!([]));
    let applied = stream.control(
        "apply",
        json!({"subtype":"reload_plugins","add_plugins":[added]}),
    );
    assert_eq!(applied["response"]["plugins"][0]["name"], "extra");
    assert_eq!(applied["response"]["mcpServers"][0]["status"], "connected");
    assert_eq!(applied["response"]["held"], Value::Null);

    std::fs::write(manifest, r#"{"name":"extra"}"#).unwrap();
    let held = stream.control(
        "hold-removal",
        json!({"subtype":"reload_plugins","hold_on_cache_impact":true}),
    );
    assert_eq!(held["response"]["held"], true);
    assert_eq!(
        held["response"]["mcpServers"],
        applied["response"]["mcpServers"]
    );
    assert_eq!(
        held["response"]["cache_impact"],
        json!({"mcp_servers_added":[],"mcp_servers_removed":["plugin:extra:docs"],"lsp_tool_change":"removes"})
    );
    let removed = stream.control("remove", json!({"subtype":"reload_plugins"}));
    assert_eq!(removed["response"]["mcpServers"], json!([]));
    stream.finish();
}

#[test]
fn sdk_reload_plugins_respects_busy_refusal_while_a_prompt_hook_is_running() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("registered")).unwrap();
    let plugin = workspace.path("added");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"added"}"#,
    )
    .unwrap();
    let mut stream = PrintStream::offline(&workspace, &["--no-session-persistence"]);
    let initialized = stream.control(
        "initialize",
        json!({
            "subtype":"initialize","hooks":{"UserPromptSubmit":[{"hookCallbackIds":["wait"]}]}
        }),
    );
    assert!(
        initialized["response"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("reload_plugins_refuse_if_busy_v1"))
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Wait for the hook."}}));
    let callback = stream.until("control_request");
    assert_eq!(callback["request"]["subtype"], "hook_callback");
    let added = json!({"type":"local","path":plugin});
    let refused = stream.control(
        "refused",
        json!({"subtype":"reload_plugins","refuse_if_busy":true,"add_plugins":[added]}),
    );
    assert_eq!(refused["subtype"], "error");
    assert_eq!(refused["error_code"], "reload_plugins_busy");
    let before = stream.control("before", json!({"subtype":"reload_plugins"}));
    assert_eq!(before["response"]["plugins"], json!([]));
    let active = stream.control(
        "accept",
        json!({"subtype":"reload_plugins","add_plugins":[added]}),
    );
    assert_eq!(active["response"]["plugins"][0]["name"], "added");
    let registered = stream.control(
        "register",
        json!({"subtype":"register_repo_root",
        "directory":"registered","reload_plugins":true}),
    );
    assert_eq!(
        registered["response"]["directory"],
        json!(workspace.path("registered"))
    );
    stream.send(json!({"type":"control_response","response":{"subtype":"success",
        "request_id":callback["request_id"],"response":{"continue":false,"stopReason":"fixture stop"}
    }}));
    assert_eq!(stream.until("result")["num_turns"], 0);
    stream.finish();
}

#[test]
fn sdk_reload_plugins_replaces_local_components_without_reconnecting_mcp() {
    let workspace = Workspace::new();
    let plugin = workspace.path("local-plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    let manifest = plugin.join(".claude-plugin/plugin.json");
    let config = |name: &str, hook: &str, mcp: Value| {
        json!({"name":"reloadable","commands":{name:{"content":"Inspect $ARGUMENTS."}},
            "hooks":{"UserPromptExpansion":[{"matcher":"^reloadable:","hooks":[
                {"type":"command","command":hook}
            ]}]},"mcpServers":mcp})
    };
    std::fs::write(
        &manifest,
        config(
            "before",
            "cat > old-hook.json; exit 2",
            json!({"docs":{
                "command":"sh","args":["${CLAUDE_PLUGIN_ROOT}/server.sh"]
            }}),
        )
        .to_string(),
    )
    .unwrap();
    std::fs::write(plugin.join("server.sh"), MCP_STDIO_FIXTURE).unwrap();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat > submit.json"
    }]}]}})
    .to_string();
    let mut child = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("MCP_CONNECTION_NONBLOCKING", "0")
        .env_remove("CLAUDE_AGENT_SDK_DISABLE_BUILTIN_AGENTS")
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--settings",
            &settings,
            "--plugin-dir",
        ])
        .arg(&plugin)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let (send, events) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send
                .send(serde_json::from_str::<Value>(&line.unwrap()).unwrap())
                .is_err()
            {
                break;
            }
        }
    });
    let mut stream = PrintStream {
        child,
        events,
        reader,
    };
    let prompt = |content| json!({"type":"user","message":{"role":"user","content":content}});
    let status = |id| {
        json!({"type":"control_request","request_id":id,
        "request":{"subtype":"mcp_status"}})
    };
    stream.send(prompt("/reloadable:before fixture"));
    let before = stream.until("result");
    assert_eq!(before["num_turns"], 0);
    assert!(workspace.path("old-hook.json").is_file());
    std::fs::remove_file(workspace.path("old-hook.json")).unwrap();
    stream.send(status("before"));
    let before_mcp = stream.until("control_response");
    assert_eq!(
        before_mcp["response"]["response"]["mcpServers"][0]["status"],
        "connected"
    );

    let skill = workspace.path(".claude/skills/local");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "Local instructions.").unwrap();
    let adopted = stream.event();
    assert_eq!(adopted["subtype"], "commands_changed", "{adopted}");
    assert!(
        adopted["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["name"] == "local"),
        "{adopted}"
    );
    std::fs::write(
        &manifest,
        config("after", "cat > new-hook.json; exit 2", json!({})).to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(plugin.join("agents")).unwrap();
    std::fs::write(plugin.join("agents/audit.md"), "Check the plugin.").unwrap();
    stream.send(prompt("/reload-plugins --force"));
    let reloaded = stream.until("result");
    assert!(
        reloaded["result"]
            .as_str()
            .is_some_and(|result| result == "Reloaded: 1 plugins · 1 skills · 5 agents · 1 hooks"),
        "{reloaded}"
    );
    assert_eq!(reloaded["session_id"], before["session_id"]);
    stream.send(status("after"));
    let after_mcp = stream.until("control_response");
    assert_eq!(
        after_mcp["response"]["response"],
        before_mcp["response"]["response"]
    );

    stream.send(prompt("/reloadable:after second"));
    let after = stream.until("result");
    assert_eq!(after["num_turns"], 0);
    assert!(!workspace.path("old-hook.json").exists());
    let hook: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("new-hook.json")).unwrap()).unwrap();
    assert_eq!(hook["command_name"], "reloadable:after");
    let submit: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("submit.json")).unwrap()).unwrap();
    assert_eq!(submit["prompt"], "/reloadable:after second");
    stream.send(prompt("/reload-skills"));
    let skills = stream.until("result");
    assert_eq!(
        skills["result"],
        "Reloaded skills: 2 available · 0 added · 0 removed."
    );
    stream.finish();
}
