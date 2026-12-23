use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn startup_company_announcements_show_the_first_entry_without_recording_it() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let transcript = workspace.path("conversation.jsonl");
    let settings = json!({
        "disableAgentView": true,
        "autoMemoryEnabled": false,
        "companyAnnouncements": [
            "\u{1b}[31mOperations notice.\u{1b}[0m\nCheck the release calendar.",
            "Other operations notice."
        ]
    });
    std::fs::write(state.path("settings.json"), settings.to_string()).unwrap();
    let server = FakeAnthropic::answering(&["Local session ready."]);
    let command = |server| {
        let mut command = noa_code_command(server, None);
        if server.is_none() {
            command
                .env("ANTHROPIC_API_KEY", "local-fixture")
                .env("ANTHROPIC_BASE_URL", "not a URL");
        }
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "90")
            .env("CLAUDE_CODE_NO_FLICKER", "1")
            .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN");
        command
    };
    let print = command(None)
        .args(["-p", "--output-format", "json", "/config --help"])
        .output()
        .unwrap();
    assert!(print.status.success(), "{}", text(&print).1);
    let (stdout, stderr) = text(&print);
    assert!(!format!("{stdout}{stderr}").contains("Operations notice."));
    serde_json::from_str::<Value>(&stdout).unwrap();
    assert!(!state.path("noa-code/interactive-started").exists());

    let first = terminal_sequence_with_stdout(
        command(Some(&server)),
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
            "--session",
            transcript.to_str().unwrap(),
        ],
        &[
            ("Check the release calendar.", ""),
            ("Enter send", "Open a local session.\r"),
            ("Local session ready.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&first);
    assert!(first.status.success(), "{screen}");
    assert!(screen.contains("\x1b[?1049h"), "{screen}");
    assert!(screen.contains("Operations notice."), "{screen}");
    assert!(!screen.contains("Other operations notice."), "{screen}");
    assert!(!screen.contains("\x1b[31mOperations notice."), "{screen}");
    assert!(state.path("noa-code/interactive-started").is_file());
    assert!(
        !std::fs::read_to_string(&transcript)
            .unwrap()
            .contains("release calendar")
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].to_string().contains("release calendar"));

    let later = terminal_sequence_with_stdout(
        command(None),
        &["--trust-project-instructions", "--auto-route"],
        &[("Enter send", "/exit\r")],
        true,
    );
    let (_, screen) = text(&later);
    assert!(later.status.success(), "{screen}");
    assert_ne!(
        screen.contains("Check the release calendar."),
        screen.contains("Other operations notice."),
        "{screen}"
    );
}

#[test]
fn company_announcements_respect_local_and_explicit_settings_in_plain_startup() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    for (file, announcement) in [
        (state.path("settings.json"), "Personal operations update."),
        (
            workspace.path(".claude/settings.json"),
            "Shared operations update.",
        ),
        (
            workspace.path(".claude/settings.local.json"),
            "Local operations update.",
        ),
    ] {
        std::fs::write(
            file,
            json!({"companyAnnouncements":[announcement]}).to_string(),
        )
        .unwrap();
    }
    for (overrides, expected) in [
        (vec![], Some("Local operations update.")),
        (
            vec!["--setting-sources", "user"],
            Some("Personal operations update."),
        ),
        (
            vec!["--setting-sources", "project"],
            Some("Shared operations update."),
        ),
        (
            vec![
                "--settings",
                r#"{"companyAnnouncements":["Launch operations update."]}"#,
            ],
            Some("Launch operations update."),
        ),
        (vec!["--settings", r#"{"companyAnnouncements":[]}"#], None),
    ] {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm");
        let mut args = vec![
            "--plain",
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ];
        args.extend(overrides);
        let output = terminal_sequence(command, &args, &[("noa-code> ", "/exit\r")]);
        let (stdout, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        let announcements = stdout
            .lines()
            .filter(|line| line.ends_with("operations update."))
            .collect::<Vec<_>>();
        assert_eq!(
            announcements,
            expected.into_iter().collect::<Vec<_>>(),
            "{stdout}"
        );
    }
}

#[test]
fn time_format_applies_live_presets_and_settings_file_patterns() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let server = FakeAnthropic::answering(&[
        "Answer with twelve-hour clock.",
        "Answer with date pattern.",
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("TZ", "JST-9")
            .env("LC_ALL", "C")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100");
        command
    };
    let select_clock = format!("{}\r", "\x1b[A".repeat(7));
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--model",
            "claude-sonnet-5-5",
            "--settings",
            r#"{"disableAgentView":true}"#,
        ],
        &[
            ("Enter send", "/config\r"),
            ("Time format                            Auto", &select_clock),
            ("24-hour UTC", "\x1b[B\r"),
            ("Set Time format to 12-hour", ""),
            ("Enter send", "Show the twelve-hour clock.\r"),
            ("elapsed · done ", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let clock = screen.split_once("elapsed · done ").unwrap().1;
    let clock = clock.lines().next().unwrap().trim_end();
    assert!(clock.ends_with(" AM") || clock.ends_with(" PM"), "{clock}");
    let file = state.path("settings.json");
    let saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["timeFormat"], "12-hour");

    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--model",
            "claude-sonnet-5-5",
            "--settings",
            r#"{"disableAgentView":true,"timeFormat":"Calendar %Y-%m-%d %H:%M"}"#,
        ],
        &[
            ("Enter send", "Show the date pattern.\r"),
            ("elapsed · done Calendar ", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let saved: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    assert_eq!(saved["timeFormat"], "12-hour");
}

#[test]
fn config_diff_tool_persists_and_shows_the_terminal_proposal_before_permission() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let note = workspace.path("note.txt");
    std::fs::write(&note, "original wording\n").unwrap();
    let server = FakeAnthropic::serving(vec![tool_batch([(
        "write-1",
        "write",
        json!({"path":note,"content":"replacement wording\n"}),
    )])]);
    let command = |server| {
        let mut command = noa_code_command(server, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let output = terminal_sequence_with_stdout(
        command(Some(&server)),
        &[
            "--settings",
            r#"{"permissions":{"ask":["Write(./note.txt)"]}}"#,
        ],
        &[
            ("Enter send", "/config diffTool=terminal\r"),
            ("Set Diff tool to terminal", ""),
            ("Enter send", "Revise the note\r"),
            ("Enter decline", "no\r"),
            ("Turn interrupted. Submit a new prompt to continue.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert_eq!(output.status.code(), Some(1), "{screen}");
    let plain = without_sgr(&screen);
    let proposal = plain.find("Approval required\r\nWrite note.txt\r\n");
    assert!(proposal.is_some(), "{screen}");
    let diff = &plain[proposal.unwrap()..];
    assert!(
        diff.find("-original wording").unwrap() < diff.find("Enter decline").unwrap(),
        "{screen}"
    );
    assert!(diff.contains("+replacement wording"), "{screen}");
    assert_eq!(
        std::fs::read_to_string(&note).unwrap(),
        "original wording\n"
    );
    assert_eq!(server.requests().len(), 1);

    let refused = command(None)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .args([
            "-p",
            "--settings",
            r#"{"diffTool":"auto"}"#,
            "/config diffTool=terminal",
        ])
        .output()
        .unwrap();
    assert!(refused.status.success(), "{}", text(&refused).1);
    assert_eq!(
        text(&refused).0.trim(),
        "Set by a higher-priority settings source."
    );
    let saved: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["diffTool"], "terminal");
}
