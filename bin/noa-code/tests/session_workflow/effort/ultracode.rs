use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::print_stream::PrintStream;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::process::Stdio;

#[test]
fn print_ultrathink_adds_context_without_changing_saved_effort() {
    use noa_code_agent::Session;
    use noa_code_core::Block;

    let workspace = Workspace::new();
    let prompt = "Compare the two options. ultrathink";
    for (label, disabled, expected) in [("enabled", "0", true), ("disabled", "1", false)] {
        let path = workspace.path(&format!("{label}.jsonl"));
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("CLAUDE_CODE_DISABLE_ULTRATHINK", disabled)
            .args([
                "-p",
                "--model",
                "claude-sonnet-5-5",
                "--effort",
                "low",
                "--session",
            ])
            .arg(&path)
            .arg(prompt)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let session =
            Session::read(&path).unwrap_or_else(|error| panic!("{error}: {}", text(&output).1));
        assert_eq!(session.config.effort, "low");
        let blocks = &session.messages[0].blocks;
        assert!(
            blocks
                .iter()
                .any(|block| matches!(block, Block::Text(text) if text.ends_with(prompt)))
        );
        assert_eq!(
            blocks.iter().any(|block| matches!(block, Block::ModelContext(text) if text.contains("requested ultrathink"))),
            expected,
        );
    }
}

#[test]
fn ultracode_launch_keeps_effort_resolution_when_workflows_are_disabled() {
    let workspace = Workspace::new();
    for (model, cap, env, effort) in [
        ("claude-opus-4-6", "max", "", "high"),
        ("claude-opus-4-7", "max", "", "xhigh"),
        ("claude-opus-4-7", "medium", "", "medium"),
        ("claude-opus-4-7", "max", "low", "low"),
    ] {
        let settings = json!({"maxEffortLevel":cap,"disableWorkflows":true}).to_string();
        let mut stream = PrintStream::offline_with_env(
            &workspace,
            &[
                "--no-session-persistence",
                "--model",
                model,
                "--effort",
                "ultracode",
                "--settings",
                &settings,
            ],
            &[("CLAUDE_CODE_EFFORT_LEVEL", env)],
        );
        let status = stream.control("status", json!({"subtype":"get_settings"}));
        let applied = &status["response"]["applied"];
        assert_eq!(applied["effort"], effort, "{status}");
        assert_eq!(applied["ultracodeRequested"], true, "{status}");
        assert_eq!(applied["ultracodeAvailable"], false, "{status}");
        assert_eq!(applied["ultracode"], false, "{status}");
        stream.finish();
    }
}

#[test]
fn sdk_ultracode_requests_keep_the_effort_and_workflow_toggle_independent() {
    let workspace = Workspace::new();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--model",
            "claude-opus-4-7",
            "--effort",
            "low",
            "--settings",
            r#"{"ultracode":true,"disableWorkflows":true}"#,
        ],
    );
    let status = stream.control("status", json!({"subtype":"get_settings"}));
    let applied = &status["response"]["applied"];
    assert_eq!(applied["effort"], "low", "{status}");
    assert_eq!(applied["ultracodeRequested"], true, "{status}");
    for (settings, effort, requested, flag_effort) in [
        (json!({"ultracode":null}), "low", false, None),
        (
            json!({"effortLevel":"medium"}),
            "medium",
            false,
            Some("medium"),
        ),
        (json!({"effortLevel":"ultracode"}), "xhigh", true, None),
        (json!({"ultracode":false}), "xhigh", false, None),
        (
            json!({"ultracode":true,"effortLevel":"high"}),
            "high",
            true,
            Some("high"),
        ),
        (
            json!({"effortLevel":"medium"}),
            "medium",
            true,
            Some("medium"),
        ),
    ] {
        let result = stream.control(
            "patch",
            json!({"subtype":"apply_flag_settings","settings":settings}),
        );
        assert_eq!(result["subtype"], "success", "{result}");
        let status = stream.control("status", json!({"subtype":"get_settings"}));
        let applied = &status["response"]["applied"];
        assert_eq!(applied["effort"], effort, "{status}");
        assert_eq!(applied["ultracodeRequested"], requested, "{status}");
        assert_eq!(applied["ultracodeAvailable"], false, "{status}");
        assert_eq!(applied["ultracode"], false, "{status}");
        assert_eq!(
            status["response"]["effective"]["effortLevel"],
            json!(flag_effort)
        );
    }
    stream.finish();
}

#[test]
fn effort_ultracode_off_overrides_the_saved_preference_for_this_session() {
    let workspace = Workspace::new();
    let user = workspace.path("config/settings.json");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    let saved = r#"{"ultracode":true,"disableWorkflows":true}"#;
    std::fs::write(&user, saved).unwrap();
    let mut stream = PrintStream::offline(
        &workspace,
        &[
            "--no-session-persistence",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "low",
        ],
    );
    let status = stream.control("before", json!({"subtype":"get_settings"}));
    assert_eq!(status["response"]["applied"]["ultracodeRequested"], true);
    let command = |stream: &mut PrintStream, content: &str| {
        stream.send(json!({"type":"user","message":{"role":"user","content":content}}));
        let result = stream.until("result");
        assert_eq!(result["local_command"], "effort", "{result}");
        assert_eq!(result["num_turns"], 0, "{result}");
        result["result"].as_str().unwrap().to_owned()
    };
    let report = command(&mut stream, "/effort ultracode off");
    assert!(
        report.contains("Ultracode off. Effort stays low."),
        "{report}"
    );
    let report = command(&mut stream, "/effort ultracode on");
    assert!(
        report.contains("Dynamic workflows are disabled"),
        "{report}"
    );
    let report = command(&mut stream, "/effort ultracode maybe");
    assert!(report.contains("ultracode [on|off]"), "{report}");
    let status = stream.control("after", json!({"subtype":"get_settings"}));
    let applied = &status["response"]["applied"];
    assert_eq!(applied["effort"], "low", "{status}");
    assert_eq!(applied["ultracodeRequested"], false, "{status}");
    assert_eq!(
        status["response"]["effective"]["ultracode"], true,
        "{status}"
    );
    stream.finish();
    assert_eq!(std::fs::read_to_string(&user).unwrap(), saved);
}

#[test]
fn effort_ultracode_activates_when_supported_and_explains_when_unavailable() {
    let workspace = Workspace::new();
    for (model, disabled, expected, expected_ultracode) in [
        (
            "claude-opus-4-6",
            "",
            "Ultracode is unavailable on claude-opus-4-6",
            false,
        ),
        (
            "claude-sonnet-5-5",
            "1",
            "Dynamic workflows are disabled",
            false,
        ),
        (
            "claude-sonnet-5-5",
            "",
            "Ultracode on. Effort stays low.",
            true,
        ),
    ] {
        let mut stream = PrintStream::offline_with_env(
            &workspace,
            &[
                "--no-session-persistence",
                "--model",
                model,
                "--effort",
                "low",
            ],
            &[("CLAUDE_CODE_DISABLE_WORKFLOWS", disabled)],
        );
        stream.send(json!({"type":"user","message":{"role":"user","content":"/effort ultracode"}}));
        let result = stream.until("result");
        assert_eq!(result["local_command"], "effort", "{result}");
        assert_eq!(result["num_turns"], 0, "{result}");
        assert!(
            result["result"].as_str().unwrap().contains(expected),
            "{result}"
        );
        let status = stream.control("after", json!({"subtype":"get_settings"}));
        assert_eq!(status["response"]["applied"]["effort"], "low", "{status}");
        if expected_ultracode {
            assert_eq!(status["response"]["applied"]["ultracode"], true, "{status}");
            assert_eq!(
                status["response"]["applied"]["ultracodeAvailable"], true,
                "{status}"
            );
        }
        stream.finish();
    }
}
