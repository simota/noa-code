use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn init_only_waits_for_startup_hooks_and_exits_silently_without_a_model() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{
        "Setup":[
            {"matcher":"init","hooks":[{"type":"command","async":true,
                "command":"cat > setup.json; test -n \"$CLAUDE_ENV_FILE\" || exit 5; printf 'setup\\n' >> order; printf 'setup output'; exit 3"}]},
            {"matcher":"maintenance","hooks":[{"type":"command","command":"touch wrong-trigger"}]}
        ],
        "SessionStart":[{"matcher":"startup","hooks":[{"type":"command","async":true,
            "command":"cat > start.json; printf 'start\\n' >> order; printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"SessionStart\",\"initialUserMessage\":\"Never start a model.\"}}'"}]}],
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"touch conversation-started"}]}],
        "SessionEnd":[{"hooks":[{"type":"command","command":"printf 'end\\n' >> order"}]}]
    }}).to_string();

    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "--init-only",
            "--maintenance",
            "--output-format",
            "stream-json",
            "--settings",
            &settings,
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", text(&output).1);
    assert!(output.stdout.is_empty(), "{}", text(&output).0);
    assert!(output.stderr.is_empty(), "{}", text(&output).1);
    assert_eq!(
        std::fs::read_to_string(workspace.path("order")).unwrap(),
        "setup\nstart\nend\n"
    );
    assert!(!workspace.path("wrong-trigger").exists());
    assert!(!workspace.path("conversation-started").exists());
    let input = |name| -> Value {
        serde_json::from_slice(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
    };
    let setup = input("setup.json");
    let start = input("start.json");
    assert_eq!(setup["hook_event_name"], "Setup");
    assert_eq!(setup["trigger"], "init");
    assert_eq!(setup["cwd"], json!(workspace.0));
    assert_eq!(start["hook_event_name"], "SessionStart");
    assert_eq!(start["source"], "startup");
    assert_eq!(setup["session_id"], start["session_id"]);
    assert!(!setup["session_id"].as_str().unwrap().is_empty());
    assert_eq!(setup["transcript_path"], start["transcript_path"]);
    assert!(!Path::new(setup["transcript_path"].as_str().unwrap()).exists());
}

#[test]
fn setup_flags_use_print_mode_when_stdout_is_piped() {
    for (flag, trigger) in [("--init", "init"), ("--maintenance", "maintenance")] {
        let workspace = Workspace::new();
        let settings = json!({"hooks":{"Setup":[{
            "matcher":trigger,
            "hooks":[{"type":"command","command":"cat > setup.json"}]
        }]}})
        .to_string();
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .args([
                flag,
                "--no-session-persistence",
                "--output-format",
                "json",
                "--settings",
                &settings,
                "/context",
            ])
            .output()
            .unwrap();

        assert!(output.status.success(), "{}", text(&output).1);
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["local_command"], "context", "{result}");
        let setup: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("setup.json")).unwrap()).unwrap();
        assert_eq!(setup["trigger"], trigger);
        assert_eq!(setup["session_id"], result["session_id"]);
        assert!(!Path::new(setup["transcript_path"].as_str().unwrap()).exists());
    }
}

#[test]
fn sdk_setup_selects_the_trigger_and_reports_failures_before_session_start() {
    for (flag, selected) in [("--init", "init"), ("--maintenance", "maintenance")] {
        let workspace = Workspace::new();
        let payload = r#"{"continue":false,"systemMessage":"ignored setup output"}"#;
        let settings = json!({"hooks":{
            "Setup":[
                {"matcher":"init","hooks":[{"type":"command","command":"/bin/sh",
                    "args":["-c","printf init > trigger; printf '%s' \"$1\"; printf setup-error >&2; exit 2","setup",payload]}]},
                {"matcher":"maintenance","hooks":[{"type":"command","command":"/bin/sh",
                    "args":["-c","printf maintenance > trigger; printf '%s' \"$1\"; printf setup-error >&2; exit 2","setup",payload]}]}
            ],
            "SessionStart":[{"matcher":"startup","hooks":[{"type":"command","command":"cat trigger"}]}]
        }}).to_string();
        let mut stream = PrintStream::offline(&workspace, &[flag, "--settings", &settings]);
        let started = stream.event();
        assert_eq!(started["subtype"], "hook_started", "{started}");
        assert_eq!(started["hook_name"], format!("Setup:{selected}"));
        let setup = stream.event();
        assert_eq!(setup["subtype"], "hook_response", "{setup}");
        assert_eq!(setup["hook_id"], started["hook_id"]);
        assert_eq!(setup["exit_code"], 2);
        assert_eq!(setup["outcome"], "error");
        assert_eq!(setup["stdout"], payload);
        assert_eq!(setup["stderr"], "setup-error");
        let started = stream.event();
        assert_eq!(started["subtype"], "hook_started", "{started}");
        assert_eq!(started["hook_name"], "SessionStart:startup");
        assert_eq!(setup["session_id"], started["session_id"]);
        let start = stream.event();
        assert_eq!(start["subtype"], "hook_response", "{start}");
        assert_eq!(start["hook_id"], started["hook_id"]);
        assert_eq!(start["stdout"], selected);
        stream.send(json!({"type":"user","message":{"role":"user","content":"/context"}}));
        let result = stream.until("result");
        assert_eq!(result["local_command"], "context", "{result}");
        assert_eq!(result["is_error"], false, "{result}");
        stream.finish();
    }
}

#[test]
fn print_setup_exports_variables_to_bash_without_injecting_hook_output() {
    let workspace = Workspace::new();
    let settings = json!({"hooks":{
        "Setup":[{"matcher":"maintenance","hooks":[{"type":"command","onFailure":"block",
            "command":"/bin/sh",
            "args":["-c","printf 'export NOA_SETUP_VALUE=setup-value\\n' > \"$CLAUDE_ENV_FILE\"; printf '%s' \"$1\"; printf 'discarded setup stderr' >&2; exit 3","setup",
                r#"{"continue":false,"systemMessage":"discarded setup context"}"#]}]}],
        "SessionStart":[{"matcher":"startup","hooks":[{"type":"command",
            "command":"printf 'kept startup context'"}]}]
    }}).to_string();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "setup-bash",
            "bash",
            json!({"command":"printf '%s' \"$NOA_SETUP_VALUE\""}),
        )]),
        reply("Maintenance finished.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--maintenance",
            "--no-session-persistence",
            "--allowedTools=Bash",
            "--settings",
            &settings,
            "Read the environment variable.",
        ])
        .output()
        .unwrap();

    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(text(&output).0.trim(), "Maintenance finished.");
    assert!(!text(&output).1.contains("discarded setup stderr"));
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let initial = requests[0]["messages"].to_string();
    assert!(initial.contains("kept startup context"), "{initial}");
    assert!(
        initial.contains("Read the environment variable."),
        "{initial}"
    );
    assert!(!initial.contains("discarded setup context"), "{initial}");
    let followup = requests[1]["messages"].to_string();
    assert!(followup.contains("setup-value"), "{followup}");
    assert!(!followup.contains("discarded setup context"), "{followup}");
}
