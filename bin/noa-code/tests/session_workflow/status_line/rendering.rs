use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn configured_status_line_renders_shell_output_and_passes_session_json() {
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "remote",
        "add",
        "origin",
        "https://fixture:placeholder@gitlab.example.test/group/subgroup/project.git?fixture=ignored",
    ]);
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command",
            "command":"test -z \"${ANTHROPIC_API_KEY-}\" || exit 2; cat > status-input.json; printf '\\033]8;;https://example.test/status\\007CUSTOM STATUS READY\\033]8;;\\007\\nsize=%sx%s\\n' \"$COLUMNS\" \"$LINES\"",
            "padding":2
        }}).to_string(),
    ).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("FORCE_HYPERLINK", "1")
        .env("TERM", "xterm");
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[("size=80x24", "/exit\r")],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("status-input.json")).unwrap())
            .unwrap();
    assert_eq!(input["model"]["id"], "claude-sonnet-5-5");
    assert_eq!(
        input["workspace"]["current_dir"],
        workspace.0.to_str().unwrap()
    );
    assert_eq!(
        input["workspace"]["repo"],
        json!({"host":"gitlab.example.test","owner":"group/subgroup","name":"project"})
    );
    assert!(input["workspace"].get("git_worktree").is_none());
    assert!(input.get("prompt_id").is_none());
    assert_eq!(input["context_window"]["current_usage"], Value::Null);
    assert_eq!(input["cost"]["total_lines_added"], 0);
    assert_eq!(input["cost"]["total_lines_removed"], 0);
    assert!(
        input["session_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    assert!(screen.contains("size=80x24"), "{screen}");
    assert!(
        screen
            .contains("\x1b]8;;https://example.test/status\x1b\\CUSTOM STATUS READY\x1b]8;;\x1b\\"),
        "{screen}"
    );
}

#[test]
fn transcript_issue_links_use_the_checkout_host_and_leave_code_unchanged() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&["remote", "add", "origin", "git@gitlab.com:team/app.git"]);
    let path = workspace.path("conversation.jsonl");
    drop(
        Session::save(
            &path,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Issue link fixture".into(),
                agent: None,
            },
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Read other/project#7.".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![
                        Block::Text(
                            "See team/project#42. Bare #5 and group/sub/project#31.\n\nInline `"
                                .into(),
                        ),
                        Block::Text("team/project#43`.\n\n~~~text\n".into()),
                        Block::Text("team/project#44\n~~~".into()),
                    ],
                },
            ],
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let show_transcript = |hyperlinks| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", "/dev/null")
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .env("FORCE_HYPERLINK", hyperlinks)
            .env("TERM", "xterm-kitty");
        terminal_sequence_with_stdout(
            command,
            &[
                "--trust-project-instructions",
                "--resume",
                path.to_str().unwrap(),
            ],
            &[
                ("Enter send", "\x0f"),
                ("team/project#44", "q"),
                ("Enter send", "/exit\r"),
            ],
            true,
        )
    };
    let result = show_transcript("1");
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(
        screen.contains(
            "\x1b]8;;https://gitlab.com/team/project/-/issues/42\x1b\\team/project#42\x1b]8;;\x1b\\"
        ),
        "{screen}"
    );
    for number in [7, 31, 43, 44] {
        assert!(!screen.contains(&format!("/-/issues/{number}")), "{screen}");
    }
    let disabled = show_transcript("0");
    let (_, plain) = text(&disabled);
    assert!(disabled.status.success(), "{plain}");
    assert!(plain.contains("See team/project#42."), "{plain}");
    assert!(!plain.contains("\x1b]8;;"), "{plain}");
}
