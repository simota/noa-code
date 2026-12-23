use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn config_menu_saves_local_notification_preferences_and_reports_higher_priority_settings() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let config = state.path("settings.json");
    let user_settings =
        json!({"preferredNotifChannel":"terminal_bell","alwaysThinkingEnabled":false});
    std::fs::write(&config, user_settings.to_string()).unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .env_remove("TMUX");
        command
    };
    let choose_ghostty = format!("{}\r", "\x1b[B".repeat(4));
    let menu = terminal_sequence_with_stdout(
        command(),
        &["repl"],
        &[
            ("Enter send", "/config\r"),
            ("Settings ·", "\x1b[A\r"),
            ("> Terminal bell", &choose_ghostty),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(menu.status.success(), "{}", text(&menu).1);
    assert!(text(&menu).1.contains("Set Local notifications to Ghostty"));

    let assignment = "/config preferredNotifChannel=notifications_disabled";
    let overridden = command()
        .args([
            "-p",
            "--settings",
            r#"{"preferredNotifChannel":"kitty"}"#,
            assignment,
        ])
        .output()
        .unwrap();
    assert!(overridden.status.success(), "{}", text(&overridden).1);
    assert_eq!(
        text(&overridden).0.trim(),
        "Set by a higher-priority settings source."
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    let mut expected = user_settings;
    expected["preferredNotifChannel"] = "ghostty".into();
    assert_eq!(saved, expected);

    let plain = terminal_sequence(
        command(),
        &["--plain"],
        &[("noa-code> ", "/config\r"), ("noa-code> ", "/exit\r")],
    );
    assert!(plain.status.success(), "{}", text(&plain).1);
    assert!(text(&plain).0.contains("Local notifications  Ghostty"));
}

#[test]
fn config_file_picker_gitignore_toggles_live_persists_and_respects_settings_files() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(workspace.path(".gitignore"), "pick-ignored.txt\n").unwrap();
    for file in ["pick-ignored.txt", "pick-visible.txt", "pick-denied.txt"] {
        std::fs::write(workspace.path(file), file).unwrap();
    }
    let global = state.path(".claude.json");
    std::fs::write(&global, r#"{"noaCodeFocusView":false}"#).unwrap();
    let settings = state.path("settings.json");
    let original_settings = r#"{"permissions":{"deny":["Read(./pick-denied.txt)"]}}"#;
    std::fs::write(&settings, original_settings).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env("CLAUDE_CODE_NO_FLICKER", "1")
            .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN");
        command
    };
    let launch = r#"{"disableAgentView":true}"#;
    let enabled = "Tab: @pick-visible.txt";
    let disabled = "Tab: @pick-ignored.txt   @pick-visible.txt";
    let select = format!("{}\r", "\x1b[B".repeat(14));
    let output = terminal_sequence_with_stdout(
        command(),
        &["--model", "claude-sonnet-5-5", "--settings", launch],
        &[
            ("Enter send", "Open @pick-"),
            (enabled, "\x15/config\r"),
            ("Respect .gitignore in file picker      On", &select),
            ("Set Respect .gitignore in file picker to false", ""),
            ("Enter send", "Open @pick-"),
            (disabled, "\x15/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("@pick-denied.txt"), "{screen}");
    let saved: Value = serde_json::from_slice(&std::fs::read(&global).unwrap()).unwrap();
    assert_eq!(saved["respectGitignore"], false);
    assert_eq!(saved["noaCodeFocusView"], false);
    assert_eq!(
        std::fs::read_to_string(&settings).unwrap(),
        original_settings
    );

    for (launch, expected) in [
        (launch, disabled),
        (
            r#"{"disableAgentView":true,"respectGitignore":true}"#,
            enabled,
        ),
    ] {
        let output = terminal_sequence_with_stdout(
            command(),
            &["--model", "claude-sonnet-5-5", "--settings", launch],
            &[("Enter send", "Open @pick-"), (expected, "\x15/exit\r")],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        assert_eq!(
            screen.contains("@pick-ignored.txt"),
            expected == disabled,
            "{screen}"
        );
        assert!(!screen.contains("@pick-denied.txt"), "{screen}");
    }
    let locked = command()
        .args([
            "-p",
            "--settings",
            r#"{"respectGitignore":true}"#,
            "/config respectGitignore=false",
        ])
        .output()
        .unwrap();
    assert!(locked.status.success(), "{}", text(&locked).1);
    assert_eq!(
        text(&locked).0.trim(),
        "Set by the active settings files or launch settings."
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(global).unwrap()).unwrap()["respectGitignore"],
        false
    );
}

#[test]
fn config_turn_duration_updates_the_completion_notice_and_persists() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        reply("First timing answer.", "end_turn"),
        reply("Second timing answer.", "end_turn"),
        reply("Third timing answer.", "end_turn"),
        reply("Fourth timing answer.", "end_turn"),
        reply("Legacy timing answer.", "end_turn"),
        reply("Print timing answer.", "end_turn"),
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env("CLAUDE_CODE_NO_FLICKER", "0");
        command
    };
    let launch = r#"{"disableAgentView":true}"#;
    let options = ["--model", "claude-sonnet-5-5", "--settings", launch];
    let output = terminal_sequence_with_stdout(
        command(),
        &options,
        &[
            ("Enter send", "First timing prompt.\r"),
            ("Turn completed", ""),
            ("Enter send", "/config showTurnDuration=false\r"),
            ("Set Show turn duration to false", ""),
            ("Enter send", "Second timing prompt.\r"),
            ("Turn completed", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let (before, after) = screen
        .split_once("Set Show turn duration to false")
        .unwrap();
    assert!(before.contains("elapsed · done "), "{screen}");
    assert!(after.contains("Second timing answer."), "{screen}");
    assert!(!after.contains("elapsed · done "), "{screen}");
    let saved =
        serde_json::from_slice::<Value>(&std::fs::read(state.path("settings.json")).unwrap())
            .unwrap();
    assert_eq!(saved["showTurnDuration"], false);

    let legacy = Workspace::new();
    std::fs::write(legacy.path(".claude.json"), r#"{"showTurnDuration":false}"#).unwrap();
    for (config, launch, visible) in [
        (&state, launch, false),
        (
            &state,
            r#"{"disableAgentView":true,"showTurnDuration":true}"#,
            true,
        ),
        (&legacy, launch, false),
    ] {
        let mut command = command();
        command
            .env("CLAUDE_CONFIG_DIR", &config.0)
            .env("XDG_STATE_HOME", &config.0);
        let output = terminal_sequence_with_stdout(
            command,
            &["--model", "claude-sonnet-5-5", "--settings", launch],
            &[
                ("Enter send", "Another timing prompt.\r"),
                ("Turn completed", ""),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        assert_eq!(screen.contains("elapsed · done "), visible, "{screen}");
    }
    let output = command()
        .args([
            "-p",
            "--model",
            "claude-sonnet-5-5",
            "--settings",
            r#"{"showTurnDuration":true}"#,
            "A timing prompt in print mode.",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout.trim(), "Print timing answer.");
    assert!(!stderr.contains("elapsed · done "), "{stderr}");
}
