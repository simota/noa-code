use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn plugin_list_reports_monitor_load_errors_without_disabling_other_components() {
    let workspace = Workspace::new();
    let plugin = workspace.path("loaded");
    let manifest = plugin.join(".claude-plugin/plugin.json");
    let monitors = plugin.join("monitors/monitors.json");
    std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
    std::fs::create_dir_all(monitors.parent().unwrap()).unwrap();
    let metadata = json!({"name":"loaded","version":"1.0.0","description":"Monitor fixture"});
    std::fs::write(&manifest, metadata.to_string()).unwrap();
    std::fs::write(&monitors, "{").unwrap();
    let list = || {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .arg("--plugin-dir")
            .arg(&plugin)
            .args(["plugin", "list", "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", text(&output));
        let entries: Value = serde_json::from_slice(&output.stdout).unwrap();
        (entries, text(&output).1)
    };
    let (entries, _) = list();
    assert_eq!(entries[0]["id"], "loaded@inline");
    assert_eq!(entries[0]["enabled"], true);
    let error = entries[0]["errors"][0].as_str().unwrap();
    assert!(error.contains("monitors load failed from"), "{error}");
    assert!(error.contains("monitors/monitors.json"), "{error}");

    let mut invalid = metadata;
    invalid["experimental"] =
        json!({"monitors":[{"name":"bad","command":false,"description":"Fixture"}]});
    std::fs::write(&manifest, invalid.to_string()).unwrap();
    let (entries, stderr) = list();
    let failed = &entries[0];
    assert_eq!(failed["id"], "inline[0]");
    assert_eq!(failed["enabled"], false);
    assert_eq!(failed["scope"], "session");
    assert_eq!(failed["version"], "unknown");
    assert_eq!(failed["installPath"], json!(plugin));
    assert_eq!(
        failed["errorDetails"],
        json!([{"type":"generic-error","path":plugin}])
    );
    assert!(
        failed["errors"][0]
            .as_str()
            .unwrap()
            .contains("experimental.monitors: Invalid input")
    );
    assert!(
        stderr.contains("experimental.monitors: Invalid input"),
        "{stderr}"
    );
}

#[test]
fn plugin_list_keeps_invalid_sideloads_in_input_order_after_loaded_plugins() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let missing = workspace.path("missing");
    let invalid = workspace.path("invalid");
    let valid = workspace.path("valid");
    for (root, manifest) in [
        (&invalid, "{"),
        (&valid, r#"{"name":"loaded","version":"2.0.0"}"#),
    ] {
        std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
        std::fs::write(root.join(".claude-plugin/plugin.json"), manifest).unwrap();
    }
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config);
    for path in ["missing", "invalid", "valid"] {
        command.args(["--plugin-dir", path]);
    }
    let output = command
        .args(["plugin", "list", "--json", "--available"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let entries = json["installed"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["id"], "loaded@inline");
    assert_eq!(entries[0]["enabled"], true);
    assert_eq!(entries[1]["id"], "inline[0]");
    assert_eq!(entries[1]["enabled"], false);
    assert_eq!(entries[1]["installPath"], json!(missing));
    assert_eq!(
        entries[1]["errorDetails"],
        json!([{"type":"path-not-found","component":"commands","path":missing}])
    );
    assert_eq!(entries[2]["id"], "inline[1]");
    assert_eq!(entries[2]["enabled"], false);
    assert_eq!(entries[2]["installPath"], json!(invalid));
}

#[test]
fn plugin_monitors_follow_the_interactive_session_and_skill_triggers() {
    let workspace = Workspace::new();
    let plugin = workspace.path("plugin with spaces");
    let manifest = plugin.join(".claude-plugin/plugin.json");
    let skill = plugin.join("skills/check/SKILL.md");
    for path in [&manifest, &skill] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    std::fs::write(
        &skill,
        "---\ndescription: Check status\n---\nReport ready.\n",
    )
    .unwrap();
    let always = json!({
        "name":"always-watch",
        "description":"Watch the fixture",
        "command":"test -f \"$CLAUDE_PLUGIN_ROOT/.claude-plugin/plugin.json\" || exit 4; printf x >> always-runs; printf '%s' \"$$\" > monitor-pid; while :; do sleep 1; done"
    });
    let on_skill = json!({
        "name":"skill-watch","description":"Watch after check",
        "command":"printf y >> skill-runs; while :; do sleep 1; done",
        "when":"on-skill-invoke:monitor-fixture:check"
    });
    let mut document = json!({
        "name":"monitor-fixture","experimental":{"monitors":[always,on_skill]}
    });
    std::fs::write(&manifest, document.to_string()).unwrap();
    let server = FakeAnthropic::answering(&["Fixture ready."; 2]);
    let output = drive_terminal(
        {
            let mut command = noa_code_command(Some(&server), None);
            command
                .current_dir(&workspace.0)
                .env("XDG_STATE_HOME", &workspace.0);
            command
        },
        &[
            "--plain",
            "--permission-mode",
            "bypassPermissions",
            "--plugin-dir",
            plugin.to_str().unwrap(),
        ],
        true,
        {
            let root = workspace.0.clone();
            let mut step = 0;
            move |screen| {
                let end = terminal_prompt(screen, "noa-code> ")?;
                let (file, input) = match step {
                    0 => ("always-runs", "/reload-plugins\n"),
                    1 => ("late-runs", "/monitor-fixture:check\n"),
                    2 => ("skill-runs", "/monitor-fixture:check\n"),
                    _ => ("skill-runs", "/exit\n"),
                };
                let deadline = Instant::now() + Duration::from_secs(2);
                while !root.join(file).is_file() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(root.join(file).is_file(), "monitor marker missing: {file}");
                if step == 0 {
                    assert!(!root.join("skill-runs").exists());
                    document["experimental"]["monitors"]
                        .as_array_mut()
                        .unwrap()
                        .push(json!({
                            "name":"late","description":"Watch after reload",
                        "command":"printf z >> late-runs; while :; do sleep 1; done"
                        }));
                    std::fs::write(&manifest, document.to_string()).unwrap();
                }
                step += 1;
                Some((end, input.to_owned()))
            }
        },
    );
    assert!(output.status.success(), "{:?}", text(&output));
    assert_eq!(
        std::fs::read_to_string(workspace.path("always-runs")).unwrap(),
        "x"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("late-runs")).unwrap(),
        "z"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("skill-runs")).unwrap(),
        "y"
    );
    let pid = std::fs::read_to_string(workspace.path("monitor-pid")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Command::new("kill")
        .args(["-0", &pid])
        .output()
        .unwrap()
        .status
        .success()
    {
        assert!(
            Instant::now() < deadline,
            "monitor {pid} survived session exit"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn plugin_monitors_stay_idle_in_print_mode_and_when_denied() {
    let workspace = Workspace::new();
    let plugin = workspace.path("fixture");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"fixture","experimental":{"monitors":[{"name":"always","command":"touch monitor-started","description":"Fixture monitor"}]}}"#,
    ).unwrap();
    let responses = FakeAnthropic::answering(&["Fixture response."]);
    let result = noa_code_command(Some(&responses), None)
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--permission-mode",
            "bypassPermissions",
            "--plugin-dir",
        ])
        .arg(&plugin)
        .arg("Respond with the fixture answer.")
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", text(&result));
    assert!(text(&result).0.contains("Fixture response."));
    assert!(!workspace.path("monitor-started").exists());
    let responses = FakeAnthropic::answering(&[]);
    let mut command = noa_code_command(Some(&responses), None);
    command.current_dir(&workspace.0);
    let result = terminal_sequence(
        command,
        &[
            "--plain",
            "--permission-mode",
            "bypassPermissions",
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--settings",
            r#"{"permissions":{"deny":["Monitor"]}}"#,
        ],
        &[("noa-code> ", "/exit\n")],
    );
    assert!(result.status.success(), "{:?}", text(&result));
    assert!(!workspace.path("monitor-started").exists());
}

#[test]
fn plugin_monitor_starts_after_a_model_invokes_the_qualified_skill() {
    let workspace = Workspace::new();
    let plugin = workspace.path("fixture");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("skills/check")).unwrap();
    std::fs::write(
        plugin.join("skills/check/SKILL.md"),
        "---\ndescription: Check status\n---\nReport ready.\n",
    )
    .unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({
            "name":"fixture","experimental":{"monitors":[
                {
                    "name":"qualified","when":"on-skill-invoke:fixture:check",
                    "description":"Watch this skill",
                    "command":"printf once >> model-monitor; while :; do sleep 1; done"
                },
                {
                    "name":"unqualified","when":"on-skill-invoke:check",
                    "description":"Watch a top-level skill",
                    "command":"touch wrong-monitor"
                }
            ]}
        })
        .to_string(),
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            ("first-skill", "Skill", json!({"skill":"fixture:check"})),
            ("repeated-skill", "Skill", json!({"skill":"fixture:check"})),
        ]),
        reply("Fixture finished.", "end_turn"),
    ]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0);
    let result = drive_terminal(
        command,
        &[
            "--plain",
            "--permission-mode",
            "bypassPermissions",
            "--plugin-dir",
            plugin.to_str().unwrap(),
        ],
        true,
        {
            let marker = workspace.path("model-monitor");
            let mut prompted = false;
            move |screen| {
                let end = terminal_prompt(screen, "noa-code> ")?;
                if !prompted {
                    prompted = true;
                    assert!(!marker.exists());
                    return Some((end, "Check the fixture.\n".into()));
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                while !marker.is_file() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert!(
                    marker.is_file(),
                    "model-invoked skill did not start its monitor"
                );
                Some((end, "/exit\n".into()))
            }
        },
    );
    assert!(result.status.success(), "{:?}", text(&result));
    assert_eq!(
        std::fs::read_to_string(workspace.path("model-monitor")).unwrap(),
        "once"
    );
    assert!(!workspace.path("wrong-monitor").exists());
}
