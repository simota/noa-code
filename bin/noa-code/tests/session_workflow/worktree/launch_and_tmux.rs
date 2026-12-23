use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::{Command, Stdio};

#[test]
fn a_named_worktree_starts_in_an_independent_checkout_and_can_be_reopened() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(workspace.path("tracked.txt"), "committed").unwrap();
    workspace.git(&["add", "tracked.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    std::fs::write(workspace.path("tracked.txt"), "main edit").unwrap();
    std::fs::write(workspace.path("untracked.txt"), "main only").unwrap();
    let launch = || {
        noa_code(
            None,
            &[
                "-p",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--worktree",
                "feature/auth",
                "--output-format",
                "stream-json",
                "--verbose",
                "/context",
            ],
            "",
        )
    };
    let worktree = workspace.path(".claude/worktrees/feature+auth");
    let first = launch();
    assert!(first.status.success(), "{}", text(&first).1);
    let stdout = text(&first).0;
    let init: Value = serde_json::from_str(stdout.lines().next().unwrap()).unwrap();
    assert_eq!(init["cwd"], worktree.to_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
        "committed"
    );
    assert!(!worktree.join("untracked.txt").exists());
    let branch = Command::new("git")
        .current_dir(&worktree)
        .args(["branch", "--show-current"])
        .output()
        .unwrap();
    assert_eq!(text(&branch).0.trim(), "worktree-feature+auth");
    std::fs::write(worktree.join("tracked.txt"), "worktree edit").unwrap();
    let second = launch();
    assert!(second.status.success(), "{}", text(&second).1);
    assert_eq!(
        std::fs::read_to_string(worktree.join("tracked.txt")).unwrap(),
        "worktree edit"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("tracked.txt")).unwrap(),
        "main edit"
    );
}

#[test]
fn worktree_tmux_runs_the_launch_in_the_created_checkout() {
    let workspace = Workspace::new();
    let project = "project's #(fixture);";
    let checkout = workspace.path(project);
    std::fs::create_dir(&checkout).unwrap();
    let repo = Workspace(checkout.clone());
    repo.init_git();
    repo.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "initial",
    ]);
    let prompt = "prompt'; touch unexpected; printf '.txt";
    std::fs::write(workspace.path(prompt), "/context").unwrap();
    let command = |launch: &str| {
        let mut command = fake_worktree_tmux(&workspace);
        command.args([
            "-p",
            "--no-session-persistence",
            "--cwd",
            launch,
            "--worktree",
            "feature/auth",
            "--tmux=classic",
            "--task-file",
            prompt,
            "--output-format",
            "stream-json",
            "--verbose",
        ]);
        command
    };
    let output = command(project)
        .env("PANE_EXECUTE", "yes")
        .env("CLAUDE_CODE_RESTRICTED", "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let init: Value = serde_json::from_str(text(&output).0.lines().next().unwrap()).unwrap();
    let isolated = repo.path(".claude/worktrees/feature+auth");
    assert_eq!(init["cwd"], json!(isolated));
    let tools = init["tools"].as_array().unwrap();
    assert!(tools.contains(&json!("Read")));
    assert!(!tools.contains(&json!("WebFetch")));
    assert!(!workspace.path("unexpected").exists());
    let trace = std::fs::read_to_string(workspace.path("tmux-trace")).unwrap();
    let attach: Vec<_> = trace.lines().collect();
    assert_eq!(attach.len(), 3, "{trace}");
    assert_eq!(attach[0], "-V");
    let name = attach[1].strip_prefix("new-session -A ").unwrap();
    assert_eq!(
        attach[2],
        format!("{}/.", isolated.to_str().unwrap().replace('#', "##")),
    );

    std::fs::create_dir(repo.path("nested")).unwrap();
    let output = command(&format!("{project}/nested"))
        .env("TMUX", "/tmp/fixture,123,0")
        .env("PANE_EXISTS", "yes")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let trace = std::fs::read_to_string(workspace.path("tmux-trace")).unwrap();
    let commands: Vec<_> = trace.lines().skip(3).collect();
    assert_eq!(commands.len(), 3, "{trace}");
    assert_eq!(commands[0..2], ["-V", "has-session"]);
    assert_eq!(commands[2], format!("switch-client ={name}"));

    let output = command(project)
        .env("TMUX", "/tmp/fixture,123,0")
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let trace = std::fs::read_to_string(workspace.path("tmux-trace")).unwrap();
    let commands: Vec<_> = trace.lines().skip(6).collect();
    assert_eq!(commands.len(), 5, "{trace}");
    assert_eq!(commands[0..2], ["-V", "has-session"]);
    assert_eq!(commands[2], format!("new-session -d {name}"));
    assert_eq!(commands[4], format!("switch-client ={name}"));
}

#[test]
fn worktree_tmux_preserves_the_hook_checkout_and_does_not_run_create_twice() {
    let workspace = Workspace::new();
    let plugin = workspace.path("plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        json!({"name":"fixture","hooks":{
            "WorktreeCreate":[{"hooks":[{"type":"command","command":
                "cat > create-input.json; mkdir ./isolated && printf './isolated\\n'"
            }]}],
        }})
        .to_string(),
    )
    .unwrap();
    let id = "43958dac-4d40-4154-8e88-849f5b000001";
    let output = fake_worktree_tmux(&workspace)
        .env("PANE_EXECUTE", "yes")
        .args(["--plugin-dir", plugin.to_str().unwrap()])
        .args([
            "--worktree",
            "--tmux",
            "--session-id",
            id,
            "-p",
            "--no-session-persistence",
            "--output-format",
            "stream-json",
            "--verbose",
            "/context",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let init: Value = serde_json::from_str(text(&output).0.lines().next().unwrap()).unwrap();
    assert_eq!(init["cwd"], json!(workspace.path("isolated")));
    assert_eq!(init["session_id"], id);
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("create-input.json")).unwrap())
            .unwrap();
    assert_eq!(input["session_id"], id);
    assert_eq!(input["hook_event_name"], "WorktreeCreate");
}

#[test]
fn worktree_tmux_rejects_missing_prerequisites_before_creating_a_checkout() {
    let workspace = Workspace::new();
    let no_worktree = fake_worktree_tmux(&workspace)
        .arg("--tmux")
        .output()
        .unwrap();
    assert!(!no_worktree.status.success());
    assert!(text(&no_worktree).1.contains("--worktree"));
    let no_tmux = fake_worktree_tmux(&workspace)
        .env("PATH", &workspace.0)
        .args(["--worktree", "demo", "--tmux"])
        .output()
        .unwrap();
    assert!(!no_tmux.status.success());
    assert!(text(&no_tmux).1.contains("tmux is required for --tmux"));
    assert!(!workspace.path(".claude/worktrees").exists());
    assert!(!workspace.path("tmux-trace").exists());
}

fn fake_worktree_tmux(workspace: &Workspace) -> Command {
    let bin = workspace.path("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let tmux = bin.join("tmux");
    noa_code_tools::subprocess::write_executable(
        &tmux,
        r#"#!/bin/sh
case "$1" in
    -V) printf '%s\n' "$1" >> "$PANE_TRACE" ;;
    has-session)
        printf '%s\n' "$1" >> "$PANE_TRACE"
        [ "$PANE_EXISTS" = yes ]
        ;;
    new-session)
        printf '%s %s %s\n%s\n' "$1" "$2" "$4" "$6" >> "$PANE_TRACE"
        while [ "$#" -gt 0 ] && [ "$1" != -- ]; do shift; done
        shift
        unset CLAUDE_CODE_SIMPLE CLAUDE_CODE_SAFE_MODE CLAUDE_CODE_RESTRICTED
        [ "$PANE_EXECUTE" != yes ] || exec "$@"
        ;;
    switch-client) printf '%s %s\n' "$1" "$3" >> "$PANE_TRACE" ;;
    *) exit 9 ;;
esac
"#,
    )
    .unwrap();
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let mut command = noa_code_command(None, None);
    std::fs::create_dir_all(workspace.path("config")).unwrap();
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .env("CLAUDE_CODE_PLUGIN_CACHE_DIR", workspace.path("registry"))
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("PANE_TRACE", workspace.path("tmux-trace"))
        .env_remove("PANE_EXECUTE")
        .env_remove("PANE_EXISTS")
        .stdin(Stdio::null());
    command
}
