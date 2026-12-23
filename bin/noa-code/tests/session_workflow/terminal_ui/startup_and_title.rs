use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn default_agents_view_is_saved_globally_and_used_only_on_argumentless_terminal_startup() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let config = state.path(".claude.json");
    let initial = json!({
        "projects": {workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}},
        "unrelatedPreference": "keep",
    });
    std::fs::write(&config, initial.to_string()).unwrap();
    let settings = state.path("settings.json");
    std::fs::write(
        &settings,
        r#"{"defaultToAgentsView":true,"companyAnnouncements":["Operations update for agent sessions."]}"#,
    )
    .unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let conversation =
        || terminal_sequence_with_stdout(command(), &[], &[("Enter send", "/exit\r")], true);
    let initial_launch = conversation();
    assert!(
        initial_launch.status.success(),
        "{}",
        text(&initial_launch).1
    );
    assert!(!text(&initial_launch).1.contains("New task › "));

    let configure = |assignment: &str| {
        let result = command()
            .args(["-p", "--output-format", "json", assignment])
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", text(&result).1);
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let saved = configure("/config defaultToAgentsView=true");
    assert_eq!(saved["result"], "Set Open agents view by default to true");
    let updated: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    let mut expected = initial;
    expected["defaultToAgentsView"] = true.into();
    assert_eq!(updated, expected);

    let view = terminal_sequence(command(), &[], &[("New task › ", "\x1b")]);
    assert!(view.status.success(), "{}", text(&view).1);
    assert!(text(&view).1.contains("New task › "));
    assert!(
        text(&view)
            .1
            .contains("Operations update for agent sessions.")
    );

    let untrusted = Workspace::new();
    let command_in_untrusted = || {
        let mut command = command();
        command.current_dir(&untrusted.0);
        command
    };
    let declined = terminal_sequence(command_in_untrusted(), &[], &[("[y/N] ", "n\n")]);
    assert!(!declined.status.success());
    assert!(text(&declined).1.contains("Workspace not trusted"));
    assert!(!text(&declined).1.contains("New task › "));
    let accepted = terminal_sequence(
        command_in_untrusted(),
        &[],
        &[("[y/N] ", "y\n"), ("New task › ", "\x1b")],
    );
    assert!(accepted.status.success(), "{}", text(&accepted).1);
    expected["projects"][untrusted.0.to_str().unwrap()] = json!({"hasTrustDialogAccepted":true});
    let trusted = terminal_sequence(command_in_untrusted(), &[], &[("New task › ", "\x1b")]);
    assert!(trusted.status.success(), "{}", text(&trusted).1);
    assert!(!text(&trusted).1.contains("[y/N] "));

    std::fs::write(&settings, r#"{"disableAgentView":true}"#).unwrap();
    let disabled_by_settings = conversation();
    assert!(
        disabled_by_settings.status.success(),
        "{}",
        text(&disabled_by_settings).1
    );
    assert!(!text(&disabled_by_settings).1.contains("New task › "));
    std::fs::write(&settings, r#"{"defaultToAgentsView":true}"#).unwrap();
    let disabled_by_environment = terminal_sequence_with_stdout(
        {
            let mut command = command();
            command.env("CLAUDE_CODE_DISABLE_AGENT_VIEW", "1");
            command
        },
        &[],
        &[("Enter send", "/exit\r")],
        true,
    );
    assert!(
        disabled_by_environment.status.success(),
        "{}",
        text(&disabled_by_environment).1
    );
    assert!(!text(&disabled_by_environment).1.contains("New task › "));

    let explicit = configure("/config defaultToAgentsView=false");
    assert_eq!(
        explicit["result"],
        "Set Open agents view by default to false"
    );
    let disabled = conversation();
    assert!(disabled.status.success(), "{}", text(&disabled).1);
    assert!(!text(&disabled).1.contains("New task › "));
    assert_eq!(
        std::fs::read_to_string(settings).unwrap(),
        r#"{"defaultToAgentsView":true}"#
    );

    let select_default = format!("{}\r", "\x1b[B".repeat(6));
    let menu = terminal_sequence_with_stdout(
        command(),
        &["repl"],
        &[
            ("Enter send", "/config\r"),
            (
                "Open agents view by default            Off",
                &select_default,
            ),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(menu.status.success(), "{}", text(&menu).1);
    assert!(
        text(&menu)
            .1
            .contains("Set Open agents view by default to true")
    );
    let updated: Value = serde_json::from_slice(&std::fs::read(config).unwrap()).unwrap();
    assert_eq!(updated, expected);

    let explicit_prompt = terminal_sequence_with_stdout(
        command(),
        &["/color blue"],
        &[("Enter send", "/exit\r")],
        true,
    );
    assert!(
        explicit_prompt.status.success(),
        "{}",
        text(&explicit_prompt).1
    );
    assert!(!text(&explicit_prompt).1.contains("New task › "));
    assert!(
        text(&explicit_prompt)
            .1
            .contains("Session color set to: blue")
    );
}

#[test]
fn ssh_terminal_version_probe_preserves_plain_prompt_input() {
    for responds in [true, false] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("SSH_TTY", "/dev/pts/42")
            .env("TERM", "xterm-256color")
            .env_remove("TERM_PROGRAM")
            .env_remove("TMUX")
            .current_dir(&workspace.0);
        let command_line = if responds {
            "/con\x1bP>|iTerm2 3.6.9\x1b\\fig preferredNotifChannel=iterm2\r"
        } else {
            "/config preferredNotifChannel=iterm2\r"
        };
        let query = "\x1b[>0q";
        let output = terminal_sequence(
            command,
            &["--plain", "--trust-project-instructions"],
            &[(query, command_line), ("noa-code> ", "/exit\r")],
        );
        assert!(output.status.success(), "{}", text(&output).1);
        let (stdout, terminal) = text(&output);
        assert!(
            stdout.contains("Set Local notifications to iTerm2"),
            "{stdout}"
        );
        assert_eq!(terminal.matches(query).count(), 1);
        assert!(!terminal.contains("iTerm2 3.6.9"));
        let saved: Value =
            serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["preferredNotifChannel"], "iterm2");
    }
}

#[test]
fn terminal_tab_reports_detected_status_and_uses_session_names() {
    const QUERY: &str = "\x1b]7501;?\x1b\\";
    let home = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &home.0)
            .env("XDG_STATE_HOME", &home.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm-256color")
            .env_remove("NOA_BIN")
            .env_remove("SSH_TTY")
            .env_remove("CLAUDE_CODE_DISABLE_TERMINAL_TITLE")
            .current_dir(&workspace.0);
        command
    };
    let supported = terminal_sequence(
        command(),
        &[
            "--plain",
            "--trust-project-instructions",
            "--name",
            "Initial",
        ],
        &[
            (QUERY, "/re\x1b]7501;?\x07name Named session\r"),
            ("\x1b]2;Named session\x1b\\", "/exit\r"),
        ],
    );
    assert!(supported.status.success(), "{}", text(&supported).1);
    let (stdout, output) = text(&supported);
    assert!(stdout.contains("Session name: Named session"), "{stdout}");
    assert!(output.contains("\x1b]2;Initial\x1b\\"), "{output}");
    assert!(
        output.contains("\x1b]7501;state=idle:app=noa-code\x1b\\"),
        "{output}"
    );
    assert!(output.contains("\x1b[22;2t") && output.contains("\x1b[23;2t"));

    let mut multiplexer = command();
    multiplexer
        .env("TMUX", "/tmp/fake,1,0")
        .env_remove("TMUX_PANE");
    let fallback = terminal_sequence(
        multiplexer,
        &[
            "--plain",
            "--trust-project-instructions",
            "--name",
            "Initial",
        ],
        &[("noa-code> ", "/exit\r")],
    );
    assert!(fallback.status.success(), "{}", text(&fallback).1);
    let fallback = text(&fallback).1;
    assert!(fallback.contains(QUERY), "{fallback}");
    assert!(fallback.contains("\x1b]2;✓ Initial\x1b\\"), "{fallback}");
    assert!(!fallback.contains("state=idle"));
    assert!(!fallback.contains("\x1bPtmux;"));
}

#[test]
fn terminal_title_settings_control_the_probe_and_rename_behavior() {
    let home = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &home.0)
            .env("XDG_STATE_HOME", &home.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm-256color")
            .env_remove("NOA_BIN")
            .env_remove("SSH_TTY")
            .env_remove("CLAUDE_CODE_DISABLE_TERMINAL_TITLE")
            .current_dir(&workspace.0);
        command
    };
    for (settings, updates_title) in [
        (
            r#"{"env":{"CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"1"}}"#,
            false,
        ),
        (r#"{"terminalTitleFromRename":false}"#, true),
    ] {
        let output = terminal_sequence(
            command(),
            &[
                "--plain",
                "--trust-project-instructions",
                "--settings",
                settings,
                "--name",
                "Hidden startup name",
            ],
            &[
                ("noa-code> ", "/rename Hidden new name\r"),
                ("noa-code> ", "/exit\r"),
            ],
        );
        assert!(output.status.success(), "{}", text(&output).1);
        let (stdout, terminal) = text(&output);
        assert!(stdout.contains("Session name: Hidden new name"), "{stdout}");
        assert_eq!(
            terminal.contains("\x1b]7501;?"),
            updates_title,
            "{terminal}"
        );
        assert_eq!(
            terminal.contains("\x1b]2;✓ noa-code\x1b\\"),
            updates_title,
            "{terminal}"
        );
        assert!(!terminal.contains("\x1b]2;✓ Hidden"));
        assert!(!terminal.contains("\x1b]2;Hidden"));
    }
}
