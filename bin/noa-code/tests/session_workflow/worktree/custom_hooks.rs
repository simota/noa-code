use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;

#[test]
fn custom_worktree_launch_uses_the_hook_path_and_session_id_without_git() {
    let workspace = Workspace::new();
    let root = workspace.path("launch");
    let config = workspace.path("config");
    let plugin = workspace.path("plugin");
    for dir in [&root, &config, &plugin.join(".claude-plugin")] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({"name":"fixture","hooks":{
            "WorktreeCreate":[{"matcher":"ignored","hooks":[{"type":"command","command":
                "test -d \"$CLAUDE_PLUGIN_ROOT\" || exit 3; cat > create-input.json; mkdir -p ./isolated; printf 'banner\\n\\033[32m./isolated\\033[0m\\n\\n'"
            }]}],
            "WorktreeRemove":[{"hooks":[{"type":"command","command":"touch unexpected-remove"}]}]
        }}).to_string(),
    )
    .unwrap();
    let id = "43958dac-4d40-4154-8e88-849f5b000001";
    let output = noa_code_command(None, None)
        .current_dir(&root)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", workspace.path("registry"))
        .env("XDG_STATE_HOME", workspace.path("state"))
        .args(["--plugin-dir", plugin.to_str().unwrap()])
        .args(["--worktree", "demo", "--session-id", id])
        .args([
            "-p",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let init: Value = serde_json::from_str(text(&output).0.lines().next().unwrap()).unwrap();
    assert_eq!(init["cwd"], json!(root.join("isolated")));
    assert_eq!(init["session_id"], id);
    let input: Value =
        serde_json::from_slice(&std::fs::read(root.join("create-input.json")).unwrap()).unwrap();
    assert_eq!(input["hook_event_name"], "WorktreeCreate");
    assert_eq!(input["name"], "demo");
    assert_eq!(input["cwd"], json!(root));
    assert_eq!(input["session_id"], id);
    assert!(input["transcript_path"].is_string());
    assert!(!root.join("unexpected-remove").exists());
    assert!(!root.join("isolated/unexpected-remove").exists());
}

#[test]
fn custom_worktree_resumes_the_bound_checkout_and_can_explicitly_rebind() {
    use noa_code_agent::MessageLog;
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let origin = workspace.path("origin");
    let config = workspace.path("config");
    for dir in [&origin, &config] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        config.join("settings.json"),
        json!({"hooks":{"WorktreeCreate":[{"hooks":[{"type":"command","command":
            "cat > create.json; mkdir -p \"$FIXTURE_WORKTREE\"; printf '%s\\n' \"$FIXTURE_WORKTREE\""
        }]}]}})
        .to_string(),
    )
    .unwrap();
    let path = workspace.path("saved.jsonl");
    let invoke = |cwd: &Path, target: &str, args: &[&str], prompt: &str| {
        noa_code_command(None, None)
            .current_dir(cwd)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", workspace.path("registry"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("FIXTURE_WORKTREE", target)
            .args(args)
            .args(["-p", "--output-format", "stream-json", "--verbose", prompt])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let init = |output: std::process::Output| -> Value {
        assert!(output.status.success(), "{:?}", text(&output));
        serde_json::from_str(text(&output).0.lines().next().unwrap()).unwrap()
    };
    let transcript = path.to_str().unwrap();
    let marker = origin.join("create.json");
    let original = origin.join("first");
    let initial = init(invoke(
        &origin,
        "./first",
        &["--worktree", "demo", "--session", transcript],
        "/color pink",
    ));
    assert_eq!(initial["cwd"], json!(original));
    let mut journal = noa_code_agent::Session::open(&path).unwrap().into_journal();
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("Original request".into())],
            },
            None,
        )
        .unwrap();
    journal
        .append(
            &Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Original answer".into())],
            },
            Some(&StopReason::EndTurn),
        )
        .unwrap();
    drop(journal);
    let saved = std::fs::read(&path).unwrap();
    let before = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(before.context.worktree.as_ref().unwrap().root, original);
    std::fs::remove_file(&marker).unwrap();
    let reopened = init(invoke(
        &origin,
        "./unexpected",
        &["--resume", transcript],
        "/context",
    ));
    assert_eq!(reopened["cwd"], json!(original));
    assert!(!marker.exists());
    assert_eq!(std::fs::read(&path).unwrap(), saved);

    let replacement = origin.join("second");
    let rebound = init(invoke(
        &origin,
        "./second",
        &["--worktree", "different", "--resume", transcript],
        "/context",
    ));
    assert_eq!(rebound["cwd"], json!(replacement));
    assert!(marker.is_file());
    let after = std::fs::read(&path).unwrap();
    assert!(after.starts_with(&saved));
    assert_eq!(
        noa_code_agent::Session::inspect(&path).unwrap().cwd,
        replacement
    );
    let reading = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(reading.messages.len(), 2);
    assert!(
        matches!(&reading.messages[1].blocks[..], [Block::Text(text)] if text == "Original answer")
    );
    assert_eq!(
        reading.context.worktree.as_ref().unwrap().name.as_deref(),
        Some("different")
    );
    assert_eq!(reading.context.worktree.unwrap().root, replacement);
    let reopened = init(invoke(
        &origin,
        "./unexpected",
        &["--resume", transcript, "--no-session-persistence"],
        "/context",
    ));
    assert_eq!(reopened["cwd"], json!(replacement));
    assert_eq!(std::fs::read(&path).unwrap(), after);

    std::fs::rename(&replacement, origin.join("previous")).unwrap();
    std::fs::create_dir(&replacement).unwrap();
    let failed = invoke(
        &origin,
        "./unexpected",
        &["--resume", transcript],
        "/context",
    );
    assert_eq!(failed.status.code(), Some(1), "{:?}", text(&failed));
    assert!(text(&failed).1.contains("worktree has been replaced"));
    assert_eq!(std::fs::read(&path).unwrap(), after);
    assert!(!origin.join("unexpected").exists());

    let id = "43958dac-4d40-4154-8e88-849f5b000002";
    let started = init(invoke(
        &origin,
        "./managed",
        &["--worktree", "managed", "--session-id", id],
        "/color pink",
    ));
    assert_eq!(started["session_id"], id);
    std::fs::remove_file(marker).unwrap();
    let resumed = init(invoke(
        &origin,
        "./unexpected",
        &["--resume", id],
        "/context",
    ));
    assert_eq!(resumed["session_id"], id);
    assert_eq!(resumed["cwd"], json!(origin.join("managed")));
    assert!(!origin.join("create.json").exists());
}

#[test]
fn custom_worktree_launch_rejects_failed_hooks_and_symlink_paths() {
    let workspace = Workspace::new();
    let root = workspace.path("launch");
    let config = workspace.path("config");
    let target = workspace.path("external");
    for dir in [&root, &config, &target] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::os::unix::fs::symlink(target, root.join("redirect")).unwrap();
    for (command, error) in [
        (
            "echo redirected >&2; exit 3",
            "hook exited with exit status: 3",
        ),
        ("true", "no worktree path"),
        ("printf './redirect\\n'", "symlink"),
        ("printf '%s/./redirect\\n' \"$PWD\"", "dot segments"),
    ] {
        std::fs::write(
            config.join("settings.json"),
            json!({"hooks":{"WorktreeCreate":[{"hooks":[{"type":"command","command":command}]}]}})
                .to_string(),
        )
        .unwrap();
        let output = noa_code_command(None, None)
            .current_dir(&root)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", workspace.path("registry"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .args([
                "--worktree",
                "demo",
                "-p",
                "--no-session-persistence",
                "/context",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{:?}", text(&output));
        let stderr = text(&output).1;
        assert!(
            stderr.contains("WorktreeCreate") && stderr.contains(error),
            "{stderr}"
        );
    }
}
