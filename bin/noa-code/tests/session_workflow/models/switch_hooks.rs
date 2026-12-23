use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn print_model_switch_hooks_gate_changes_and_run_the_post_hook_after_acceptance() {
    for (target, policy, allowed, saw_hooks) in [
        ("sonnet[1m]", "allow", true, true),
        ("sonnet", "deny", false, true),
        ("sonnet", "ask", false, true),
        ("opus", "deny", true, false),
        ("tenant/custom", "allow", true, true),
    ] {
        let workspace = Workspace::new();
        let settings = json!({
            "env":{"ANTHROPIC_CUSTOM_MODEL_OPTION":"tenant/custom"},
            "hooks":{
                "PreModelSwitch":[
                    {"matcher":"claude-sonnet-5-5","hooks":[{"type":"command","command":format!("cat > before.json; printf '%s\\n' '{{\"systemMessage\":\"before fixture\",\"hookSpecificOutput\":{{\"hookEventName\":\"PreModelSwitch\",\"permissionDecision\":\"{policy}\",\"permissionDecisionReason\":\"fixture policy\"}}}}'")}]},
                    {"matcher":"claude-opus-5-5","hooks":[{"type":"command","command":"cat > unmatched.json"}]}
                ],
                "PostModelSwitch":[{"hooks":[{"type":"command","command":"cat > after.json"}]}]
            }
        });
        let output = noa_code_in_state(
            None,
            &[
                "-p",
                "--no-session-persistence",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--model",
                "opus",
                "--settings",
                &settings.to_string(),
                &format!("/model {target}"),
            ],
            "",
            None,
            Some(&workspace.0),
        );
        let (stdout, stderr) = text(&output);
        assert!(
            output.status.success(),
            "{target} {policy}\n{stdout}\n{stderr}"
        );
        assert_eq!(stdout.starts_with("Set model to"), allowed, "{stdout}");
        assert_eq!(stdout.contains("before fixture"), saw_hooks, "{stdout}");
        assert_eq!(workspace.path("before.json").exists(), saw_hooks);
        assert_eq!(
            workspace.path("unmatched.json").exists(),
            target == "tenant/custom"
        );
        assert_eq!(workspace.path("after.json").exists(), allowed && saw_hooks);
        if saw_hooks {
            let before: Value =
                serde_json::from_slice(&std::fs::read(workspace.path("before.json")).unwrap())
                    .unwrap();
            assert_eq!(before["from_model"], "claude-opus-5-5");
            assert_eq!(
                before["to_model"],
                if target == "tenant/custom" {
                    target
                } else {
                    "claude-sonnet-5-5"
                }
            );
            assert_eq!(before["requested_model"], target);
            assert_eq!(before["source"], "command");
            assert_eq!(before["context_tokens"], 0);
            assert_eq!(before["prompt_cache_warm"], false);
            assert_eq!(before["hook_event_name"], "PreModelSwitch");
            if allowed {
                let after: Value =
                    serde_json::from_slice(&std::fs::read(workspace.path("after.json")).unwrap())
                        .unwrap();
                let mut expected = before;
                expected["hook_event_name"] = json!("PostModelSwitch");
                assert_eq!(after, expected);
            }
        }
        if !allowed {
            assert!(
                stdout.contains("blocked by a PreModelSwitch hook: fixture policy"),
                "{stdout}"
            );
            assert_eq!(stdout.contains("interactively to confirm"), policy == "ask");
        }
    }
}

#[test]
fn interactive_model_switch_hooks_can_ask_before_changing_model() {
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_AUTH_TOKEN", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("TERM", "xterm");
    let settings = json!({"hooks": {
        "PreModelSwitch": [{"hooks":[{"type":"command","command":"printf '%s\\n' '{\"hookSpecificOutput\":{\"hookEventName\":\"PreModelSwitch\",\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"Confirm fixture switch\"}}'"}]}]
    }});
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--plain",
            "--model",
            "opus",
            "--settings",
            &settings.to_string(),
        ],
        &[
            ("noa-code> ", "/model sonnet\n"),
            ("Confirm fixture switch", "\x1b"),
            ("noa-code> ", "/model sonnet\n"),
            ("Confirm fixture switch", "\x1b[B\r"),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Model unchanged."), "{screen}");
    assert_eq!(
        screen.matches("Set model to `claude-sonnet-5-5`").count(),
        1,
        "{screen}"
    );
}
