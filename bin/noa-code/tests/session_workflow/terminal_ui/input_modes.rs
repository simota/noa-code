use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::terminal::drive_terminal_with_input;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn screen_reader_launch_resolves_trusted_preferences_and_uses_scrolling_text() {
    let state = Workspace::new();
    let work = Workspace::new();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm-256color")
            .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env_remove("CLAUDE_AX_SCREEN_READER")
            .current_dir(&work.0);
        command
    };
    std::fs::create_dir(work.path(".claude")).unwrap();
    std::fs::write(
        work.path(".claude/settings.json"),
        r#"{"axScreenReader":true,"env":{"CLAUDE_AX_SCREEN_READER":"1"}}"#,
    )
    .unwrap();
    let run = |command, extra: &[&str], prompt| {
        let mut args = vec!["--trust-project-instructions"];
        args.extend_from_slice(extra);
        terminal_sequence_with_stdout(command, &args, &[(prompt, "/exit\r")], true)
    };
    let no_source = run(command(), &[], "Enter send");
    assert!(no_source.status.success(), "{}", text(&no_source).1);
    assert!(
        text(&no_source)
            .1
            .contains("Screen reader mode is off: project settings can't turn it on.")
    );

    std::fs::write(state.path("settings.json"), r#"{"axScreenReader":true}"#).unwrap();
    let from_settings = run(command(), &[], "you: ");
    assert!(from_settings.status.success(), "{}", text(&from_settings).1);
    assert!(
        text(&from_settings)
            .1
            .contains("[Screen Reader Mode: on via settings]")
    );
    assert!(!text(&from_settings).1.contains("\x1b[?1049h"));

    let mut forced_off = command();
    forced_off.env("CLAUDE_AX_SCREEN_READER", "0");
    let disabled = run(forced_off, &[], "Enter send");
    assert!(disabled.status.success(), "{}", text(&disabled).1);
    assert!(!text(&disabled).1.contains("Screen Reader Mode"));

    let mut forced_on = command();
    forced_on
        .env("CLAUDE_AX_SCREEN_READER", "0")
        .env("CLAUDE_AX_STARTUP_QUIET_MS", "60000");
    let from_flag = terminal_sequence_with_stdout(
        forced_on,
        &["--trust-project-instructions", "--ax-screen-reader"],
        &[
            ("[Screen Reader Mode: on via flag]", "/"),
            ("you: ", "exit\r"),
        ],
        true,
    );
    assert!(from_flag.status.success(), "{}", text(&from_flag).1);
    assert!(!text(&from_flag).1.contains("\x1b[?1049h"));

    let result = command()
        .args([
            "-p",
            "--ax-screen-reader",
            "--trust-project-instructions",
            "/terminal-setup",
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", text(&result).1);
    assert!(!text(&result).1.contains("Screen Reader Mode"));
    assert!(
        text(&result)
            .0
            .contains("/terminal-setup requires an interactive terminal")
    );
}

#[test]
fn screen_reader_numbered_menus_retry_and_preserve_effort_save_scope() {
    let config = Workspace::new();
    let work = Workspace::new();
    let settings = config.path("settings.json");
    std::fs::write(&settings, r#"{"preferredNotifChannel":"terminal_bell"}"#).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("XDG_STATE_HOME", &config.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm-256color")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
        .env_remove("CLAUDE_AX_SCREEN_READER")
        .current_dir(&work.0);
    let editable_menu = "Press Enter to submit or Escape to cancel: \x1b[?2004h";
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--ax-screen-reader",
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[
            ("you: ", "/effort\r"),
            (editable_menu, "0\r"),
            (editable_menu, "s 1\x17!\x17\x19\x1by\x04"),
            ("you: ", "/effort\r"),
            (editable_menu, "\x1b"),
            ("you: ", "/effort status\r"),
            ("you: ", "/effort\r"),
            ("Select with numbers [1-5]", "3\r"),
            ("you: ", "/config\r"),
            ("Select with numbers [1-26]", "24\r"),
            ("Select with numbers [1-7]", "5\r"),
            ("you: ", "/config\r"),
            ("Select with numbers [1-26]", "10\r"),
            ("you: ", "/exit\r"),
        ],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (_, output) = text(&output);
    assert!(output.contains("Choose a number from 1 to 5."), "{output}");
    assert!(
        output.contains("Set effort level to low (this session only)"),
        "{output}"
    );
    assert!(output.contains("Effort unchanged."), "{output}");
    assert!(output.contains("Effort level: low"), "{output}");
    assert!(output.contains("Set effort level to high"), "{output}");
    assert!(
        output.contains("Set Local notifications to Kitty"),
        "{output}"
    );
    assert!(output.contains("Set Verbose output to true"), "{output}");
    assert!(!output.contains("\x1b[?1049h"));
    assert!(!output.contains("\x1b[2J"));
    let saved: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    assert_eq!(saved["preferredNotifChannel"], "kitty");
    assert_eq!(saved["verbose"], true);
    assert_eq!(
        saved["modelSettings"]["claude-sonnet-5-5"]["effortLevel"],
        "high"
    );
}

#[test]
fn plain_workspace_confirmation_edits_the_answer_before_control_d() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut stage = 0;
    let output = drive_terminal_with_input(
        diff_panel_command(&workspace, &state),
        &["--plain", "--model", "sonnet"],
        true,
        move |screen| {
            let answer = match stage {
                0 => {
                    let prompt = terminal_prompt(screen, "Trust this workspace? [y/N] ")?;
                    let raw = terminal_prompt(&screen[prompt..], "\x1b[?2004h")?;
                    (prompt + raw, "ywrong\x01\x1b[C\x0b\x04")
                }
                1 => (terminal_prompt(screen, "noa-code> ")?, "/exit\r"),
                _ => return None,
            };
            stage += 1;
            Some((answer.0, answer.1.to_owned()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("noa-code> "), "{screen}");
}

#[test]
fn apple_terminal_option_enter_inserts_a_newline_in_plain_mode() {
    let state = Workspace::new();
    let work = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm-256color")
        .env("TERM_PROGRAM", "Apple_Terminal")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env_remove("NOA_BIN")
        .env_remove("SSH_TTY")
        .env_remove("TMUX")
        .current_dir(&work.0);
    let output = terminal_sequence(
        command,
        &["--plain", "--trust-project-instructions"],
        &[
            (
                "noa-code> ",
                "/config\x1b\rpreferredNotifChannel=terminal_bell\r",
            ),
            ("noa-code> ", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, terminal) = text(&output);
    assert!(
        stdout.contains("Set Local notifications to Terminal bell"),
        "{stdout}"
    );
    assert!(!terminal.contains("\x1b]7501;"));
}

#[test]
fn kitty_keyboard_mode_balances_the_terminal_stack_and_enables_shift_enter() {
    let state = Workspace::new();
    let work = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "foot")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .current_dir(&work.0);
    let output = terminal_sequence(
        command,
        &["--plain", "--trust-project-instructions"],
        &[
            (
                "noa-code> ",
                "/config\x1b[13;2upreferredNotifChannel=terminal_bell\x1b[13u",
            ),
            ("noa-code> ", "/exit\x1b[13u"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let (stdout, terminal) = text(&output);
    assert!(
        stdout.contains("Set Local notifications to Terminal bell"),
        "{stdout}"
    );
    for (mode, _) in terminal.match_indices("noa-code> ") {
        assert!(
            terminal[..mode]
                .rsplit_once("\x1b[>5u")
                .is_some_and(|(_, rest)| !rest.contains("\x1b[<1u")),
            "{terminal}"
        );
    }
    assert_eq!(terminal.matches("\x1b[>5u").count(), 2, "{terminal}");
    assert_eq!(terminal.matches("\x1b[<1u").count(), 2, "{terminal}");
}

#[test]
fn kitty_keyboard_mode_is_restored_before_leaving_agent_view() {
    let state = Workspace::new();
    let work = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("TERM", "foot")
        .current_dir(&work.0);
    let output = terminal_sequence(command, &["agents"], &[("New task › ", "\x1b[27u")]);
    assert!(output.status.success(), "{}", text(&output).1);
    let (_, terminal) = text(&output);
    let (_, alternate) = terminal
        .split_once("\x1b[?1049h")
        .expect("alternate screen");
    let (alternate, main) = alternate.split_once("\x1b[?1049l").expect("main screen");
    assert!(alternate.contains("\x1b[>5u"), "{alternate}");
    assert!(alternate.contains("\x1b[<1u"), "{alternate}");
    assert!(!main.contains("\x1b[<1u"), "{main}");
}

#[test]
fn backslash_enter_continues_plain_and_screen_reader_prompts() {
    for (mode, prompt) in [("--plain", "noa-code> "), ("--ax-screen-reader", "you: ")] {
        let state = Workspace::new();
        let work = Workspace::new();
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "dumb")
            .env_remove("TERM_PROGRAM")
            .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .current_dir(&work.0);
        let output = terminal_sequence(
            command,
            &[mode, "--trust-project-instructions"],
            &[
                (prompt, "/config\\\rpreferredNotifChannel=terminal_bell\r"),
                (prompt, "/exit\r"),
            ],
        );
        let (stdout, terminal) = text(&output);
        assert!(output.status.success(), "{mode}: {terminal}");
        assert!(
            stdout.contains("Set Local notifications to Terminal bell"),
            "{mode}: {stdout}\n{terminal}"
        );
        let saved: Value =
            serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["preferredNotifChannel"], "terminal_bell", "{mode}");
    }
}

#[test]
fn terminal_setup_installs_shift_enter_in_zed_and_keeps_existing_bindings() {
    let config = Workspace::new();
    let work = Workspace::new();
    let editor = config.path("zed");
    std::fs::create_dir(&editor).unwrap();
    let keymap = editor.join("keymap.json");
    let original = "[\n  // My shortcuts\n  {\"context\":\"Terminal\",\"bindings\":{\"ctrl+q\":\"terminal::Clear\"}},\n]\n";
    std::fs::write(&keymap, original).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("HOME", &config.0)
        .env("XDG_CONFIG_HOME", &config.0)
        .env("XDG_STATE_HOME", &config.0)
        .env("CLAUDE_CONFIG_DIR", &config.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .env("TERM_PROGRAM", "zed")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env_remove("TMUX")
        .env_remove("STY")
        .env_remove("SSH_TTY")
        .env_remove("SSH_CONNECTION")
        .current_dir(&work.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--plain", "--trust-project-instructions"],
        &[
            ("noa-code> ", "/terminal-setup\r"),
            (
                "Installed Zed terminal Shift+Enter key binding.",
                "/terminal-setup\r",
            ),
            (
                "Zed terminal Shift+Enter key binding already configured.",
                "/exit\r",
            ),
        ],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let changed = std::fs::read_to_string(&keymap).unwrap();
    assert!(changed.contains("// My shortcuts"), "{changed}");
    assert!(
        changed.contains("\"ctrl+q\":\"terminal::Clear\""),
        "{changed}"
    );
    assert_eq!(changed.matches("\"shift-enter\"").count(), 1);
    assert!(
        changed.contains(r#"["terminal::SendText","\u001b\r"]"#),
        "{changed}"
    );
    let backups = std::fs::read_dir(&editor)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "bak"))
        .collect::<Vec<_>>();
    assert_eq!(backups.len(), 1);
    assert_eq!(std::fs::read_to_string(&backups[0]).unwrap(), original);
}
