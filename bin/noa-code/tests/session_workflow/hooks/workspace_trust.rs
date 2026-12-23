use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal_with_input;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn interactive_settings_hooks_use_the_workspaces_saved_trust() {
    let workspace = Workspace::new();
    let repository = workspace.path("repository");
    workspace.git(&["init", "-q", repository.to_str().unwrap()]);
    let nested = repository.join("nested");
    std::fs::create_dir_all(nested.join(".claude")).unwrap();
    std::fs::create_dir_all(repository.join(".claude")).unwrap();
    std::fs::create_dir(workspace.path("config")).unwrap();
    for (path, command) in [
        (nested.join(".claude/settings.json"), "touch project-hook"),
        (
            repository.join(".claude/settings.local.json"),
            "touch repo-local-hook",
        ),
    ] {
        std::fs::write(
            path,
            json!({"hooks":{"SessionStart":[{"matcher":"startup","hooks":[
                {"type":"command","command":command}
            ]}]}})
            .to_string(),
        )
        .unwrap();
    }
    for (trusted_path, accepted, project, local) in [
        (&repository, json!(true), true, true),
        (&nested, json!(true), true, true),
        (&workspace.0, json!(true), false, false),
        (&repository, json!("true"), false, false),
        (
            &repository.join("nested-sibling"),
            json!(true),
            false,
            false,
        ),
    ] {
        let trust = json!({"projects":{(trusted_path.to_str().unwrap()):{
            "hasTrustDialogAccepted":accepted
        }}});
        std::fs::write(workspace.path("config/.claude.json"), trust.to_string()).unwrap();
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&nested)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint");
        let output = drive_terminal_with_input(
            command,
            &["repl", "--plain", "--trust-project-instructions"],
            false,
            |text| {
                terminal_prompt(text, "noa-code> ")
                    .map(|end| (end, "/exit\n".into()))
                    .or_else(|| {
                        terminal_prompt(text, "Trust this workspace? [y/N] ")
                            .map(|end| (end, "\n".into()))
                    })
            },
        );
        assert_eq!(output.status.success(), project, "{:?}", text(&output));
        for (marker, expected) in [("project-hook", project), ("repo-local-hook", local)] {
            let path = nested.join(marker);
            assert_eq!(path.is_file(), expected, "{trusted_path:?}: {marker}");
            if expected {
                std::fs::remove_file(path).unwrap();
            }
        }
    }
}

#[test]
fn interactive_workspace_approval_precedes_hooks_and_persists_for_reopen() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    std::fs::create_dir_all(project.join(".claude")).unwrap();
    std::fs::create_dir(&config).unwrap();
    workspace.git(&["init", "-q", project.to_str().unwrap()]);
    workspace.git(&[
        "-C",
        project.to_str().unwrap(),
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "Fixture",
    ]);
    for (path, name) in [
        (project.join(".claude/settings.json"), "project"),
        (config.join("settings.json"), "user"),
    ] {
        std::fs::write(
            path,
            json!({"hooks":{"SessionStart":[{"matcher":"startup","hooks":[
                {"type":"command","command":format!("printf '.\\n' >> {name}-hook")}
            ]}]}})
            .to_string(),
        )
        .unwrap();
    }
    let guide = project.join("CLAUDE.md");
    std::fs::write(&guide, "Workspace fixture instructions.\n").unwrap();
    let settings_path = config.join("settings.json");
    let mut user_settings: Value =
        serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
    user_settings["hooks"]["InstructionsLoaded"] = json!([{"hooks":[
        {"type":"command","command":"cat >> loaded-guides.jsonl"}
    ]}]);
    std::fs::write(&settings_path, user_settings.to_string()).unwrap();
    let command = |cwd: &Path| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(cwd)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm-256color");
        command
    };
    let state = config.join(".claude.json");
    let rejected_worktree = drive_terminal_with_input(
        command(&project),
        &["repl", "--plain", "--worktree", "rejected"],
        false,
        |_| None,
    );
    assert!(!rejected_worktree.status.success());
    assert!(
        text(&rejected_worktree)
            .1
            .contains("approve it before creating a worktree")
    );
    assert!(!project.join(".claude/worktrees").exists());
    let denied = drive_terminal_with_input(command(&project), &["repl"], true, |output| {
        terminal_prompt(output, "Trust this workspace").map(|end| (end, "\r".into()))
    });
    assert!(!denied.status.success(), "{:?}", text(&denied));
    assert!(text(&denied).1.contains("Workspace not trusted."));
    let cancelled = drive_terminal_with_input(command(&project), &["repl"], true, |output| {
        terminal_prompt(output, "Trust this workspace").map(|end| (end, "\x1b".into()))
    });
    assert!(cancelled.status.success(), "{:?}", text(&cancelled));
    assert!(!state.exists());
    assert!(!project.join("loaded-guides.jsonl").exists());
    for name in ["user-hook", "project-hook"] {
        assert!(!project.join(name).exists());
    }

    let before = project.clone();
    let approved = drive_terminal_with_input(
        command(&project),
        &["repl", "--plain"],
        false,
        move |output| {
            if let Some(end) = terminal_prompt(output, "Trust this workspace? [y/N] ") {
                assert!(!before.join("user-hook").exists());
                assert!(!before.join("project-hook").exists());
                return Some((end, "y\n".into()));
            }
            terminal_prompt(output, "noa-code> ").map(|end| (end, "/exit\n".into()))
        },
    );
    assert!(approved.status.success(), "{:?}", text(&approved));
    let saved: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
    assert_eq!(
        saved["projects"][project.to_str().unwrap()]["hasTrustDialogAccepted"],
        true
    );
    assert!(
        std::fs::read_to_string(project.join("loaded-guides.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .any(|event| event["file_path"] == json!(guide))
    );

    let reopened =
        drive_terminal_with_input(command(&project), &["repl", "--plain"], false, |output| {
            terminal_prompt(output, "noa-code> ").map(|end| (end, "/exit\n".into()))
        });
    assert!(reopened.status.success(), "{:?}", text(&reopened));
    for name in ["user-hook", "project-hook"] {
        assert_eq!(
            std::fs::read_to_string(project.join(name)).unwrap(),
            ".\n.\n"
        );
    }

    let home = workspace.path("home");
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    std::fs::copy(
        project.join(".claude/settings.json"),
        home.join(".claude/settings.json"),
    )
    .unwrap();
    for count in 1..=2 {
        let mut command = command(&home);
        command.env("HOME", &home);
        let run = drive_terminal_with_input(command, &["repl", "--plain"], false, |output| {
            terminal_prompt(output, "Trust this workspace? [y/N] ")
                .map(|end| (end, "y\n".into()))
                .or_else(|| {
                    terminal_prompt(output, "noa-code> ").map(|end| (end, "/exit\n".into()))
                })
        });
        assert!(run.status.success(), "{:?}", text(&run));
        assert!(text(&run).1.contains("Trust this workspace? [y/N] "));
        assert_eq!(
            std::fs::read_to_string(home.join("project-hook")).unwrap(),
            ".\n".repeat(count)
        );
        let current: Value = serde_json::from_slice(&std::fs::read(&state).unwrap()).unwrap();
        assert_eq!(saved, current);
    }
}
