use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::Duration;

#[test]
fn spinner_verbs_append_replace_and_respect_reduce_motion_in_the_same_session() {
    for (mode, reduced_motion) in [("replace", false), ("append", false), ("replace", true)] {
        let workspace = Workspace::new();
        let config = workspace.path("config");
        std::fs::create_dir(&config).unwrap();
        let server = FakeAnthropic::serving_requests(
            1,
            |_| {
                std::thread::sleep(Duration::from_millis(2500));
                reply("Spinner fixture finished.", "end_turn")
            },
            || {},
        );
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("TERM", "xterm");
        let settings = json!({
            "disableAgentView":true,
            "spinnerVerbs":{"mode":mode,"verbs":["Inspecting fixture", "Reading fixture"]},
        });
        let mut steps = Vec::new();
        if reduced_motion {
            steps.push(("Enter send", "/config prefersReducedMotion=true\r"));
        }
        steps.extend([
            ("Enter send", "Try the spinner fixture.\r"),
            ("Spinner fixture finished.", ""),
            ("Enter send", "/exit\r"),
        ]);
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--model",
                "claude-sonnet-5-5",
                "--settings",
                &settings.to_string(),
            ],
            &steps,
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        assert!(screen.contains("Inspecting fixture ·"));
        assert_eq!(
            screen.contains("Working · /btw"),
            mode == "append",
            "{screen}"
        );
        assert_eq!(
            screen.contains("Reading fixture ·"),
            mode == "replace" && !reduced_motion,
            "{screen}"
        );
        if reduced_motion {
            assert!(screen.contains("Set Reduce motion to true"), "{screen}");
            let saved: Value =
                serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap())
                    .unwrap();
            assert_eq!(saved["prefersReducedMotion"], true);
        }
    }
}

#[test]
fn spinner_tips_respect_scope_toggles_and_cooldown_across_restarts() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    let tips_file = workspace.path("tips.json");
    std::fs::write(
        &tips_file,
        r#"{"tips":[{"id":"first","text":"Check fixture status","cooldownSessions":2,"priority":10}]}"#,
    )
    .unwrap();
    let settings = config.join("settings.json");
    std::fs::write(
        &settings,
        json!({"spinnerTipsEnabled":false,"spinnerTipsOverride":{
            "tipsFile":tips_file,"label":"Fixture tip","excludeDefault":true
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"spinnerTipsOverride":{"label":"Project label","tips":["Read the fixture guide",{"id":"rejected","priority":10,"text":"Ignored project object"}]}}"#,
    )
    .unwrap();

    for (run, expected) in [
        (0, None),
        (1, Some("Fixture tip: Check fixture status")),
        (2, Some("Tip: Read the fixture guide")),
        (3, Some("Fixture tip: Check fixture status")),
    ] {
        let server = FakeAnthropic::serving_requests(
            1,
            |_| {
                std::thread::sleep(Duration::from_millis(1400));
                reply("Tips fixture finished.", "end_turn")
            },
            || {},
        );
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("TERM", "xterm");
        let mut steps = Vec::new();
        if run <= 1 {
            steps.push(("Enter send", "/config spinnerTipsEnabled=true\r"));
        }
        steps.extend([
            ("Enter send", "Try the tips fixture.\r"),
            ("Tips fixture finished.", ""),
            ("Enter send", "/exit\r"),
        ]);
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--model",
                "claude-sonnet-5-5",
                "--settings",
                if run == 0 {
                    r#"{"disableAgentView":true,"spinnerTipsEnabled":false}"#
                } else {
                    r#"{"disableAgentView":true}"#
                },
            ],
            &steps,
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        if let Some(expected) = expected {
            assert!(screen.contains(expected), "{screen}");
        } else {
            assert!(
                screen.contains("Set by the active project, local, or launch settings."),
                "{screen}"
            );
            assert!(!screen.contains("Tip: Read the fixture guide"), "{screen}");
        }
        assert!(!screen.contains("Ignored project object"), "{screen}");
        assert!(!screen.contains("Project label"), "{screen}");
        assert!(!screen.contains("Tip: Use /help"), "{screen}");
        assert_eq!(
            screen.contains("Fixture tip: Check fixture status"),
            matches!(run, 1 | 3)
        );
        if run == 1 {
            assert!(screen.contains("Set Show tips to true"), "{screen}");
            let saved: Value = serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
            assert_eq!(saved["spinnerTipsEnabled"], true);
        }
    }
}

#[test]
fn max_prose_width_wraps_live_and_saved_replies_but_keeps_code_tables_and_print() {
    let prose = "Prose begins with a series of words that should end on another row.";
    let code = "let example = A_SINGLE_LINE_OF_CODE_THAT_SHOULD_RETAIN_ITS_TERMINAL_WIDTH;";
    let code_row = &code["let ".len()..];
    let table = "| A TABLE HEADER THAT SHOULD KEEP THE FULL TERMINAL WIDTH | Column B |";
    let body = format!(
        "{prose}\n\n\x60\x60\x60rust\n{code}\n\x60\x60\x60\n\n{table}\n| --- | --- |\n| one | two |\n\nWidth fixture finished."
    );
    let settings = r#"{"disableAgentView":true,"maxProseWidth":40}"#;
    for renderer in ["0", "1"] {
        let check_rendered_table = |screen: &str| {
            let rule = "─".repeat(48);
            assert!(screen.contains(&format!("├{rule}┼{rule}┤")), "{screen}");
            assert!(
                screen.contains("A TABLE HEADER THAT SHOULD KEEP THE FULL"),
                "{screen}"
            );
            assert!(screen.contains("TERMINAL WIDTH"), "{screen}");
            assert!(screen.contains("Column B"), "{screen}");
        };
        let workspace = Workspace::new();
        let session = workspace.path("conversation.jsonl");
        let model_reply = body.clone();
        let server =
            FakeAnthropic::serving_requests(1, move |_| reply(&model_reply, "end_turn"), || {});
        let command = |server| {
            let mut command = noa_code_command(server, None);
            command
                .current_dir(&workspace.0)
                .env("XDG_STATE_HOME", &workspace.0)
                .env("TERM", "xterm")
                .env("NOA_TEST_TERMINAL_COLUMNS", "100")
                .env("CLAUDE_CODE_NO_FLICKER", renderer)
                .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN");
            command
        };
        let output = terminal_sequence_with_stdout(
            command(Some(&server)),
            &[
                "--model",
                "claude-sonnet-5-5",
                "--session",
                session.to_str().unwrap(),
                "--settings",
                settings,
            ],
            &[
                ("Enter send", "Try prose wrapping.\r"),
                ("Width fixture finished.", ""),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        let row_end = if renderer == "1" { "\x1b[" } else { "\r\n" };
        assert!(
            screen.contains(&format!(
                "Prose begins with a series of words that{row_end}"
            )),
            "{screen}"
        );
        assert!(screen.contains("should end on another row."), "{screen}");
        assert!(!screen.contains(prose), "{screen}");
        assert!(screen.contains(code_row), "{screen}");
        if renderer == "1" {
            check_rendered_table(&screen);
        } else {
            assert!(screen.contains(table), "{screen}");
        }

        let output = terminal_sequence_with_stdout(
            command(Some(&server)),
            &[
                "--model",
                "claude-sonnet-5-5",
                "--resume",
                session.to_str().unwrap(),
                "--settings",
                settings,
            ],
            &[
                ("Enter send", "\x0f"),
                ("Conversation ·", "\x0f"),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        assert!(!screen.contains(prose), "{screen}");
        assert!(screen.contains("should end on another row."), "{screen}");
        assert!(screen.contains(code_row), "{screen}");
        check_rendered_table(&screen);
        let stored = noa_code_agent::Session::read(&session).unwrap();
        assert!(
            stored
                .messages
                .iter()
                .any(|message| { noa_code_agent::response_text(&message.blocks) == body })
        );
    }

    let workspace = Workspace::new();
    let model_reply = body.clone();
    let server =
        FakeAnthropic::serving_requests(1, move |_| reply(&model_reply, "end_turn"), || {});
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
        .args([
            "-p",
            "--model",
            "claude-sonnet-5-5",
            "--settings",
            settings,
            "Return prose.",
        ])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(stdout.trim(), body);
}

#[test]
fn max_prose_width_wraps_side_questions_while_idle_working_and_using_a_screen_reader() {
    let prose = "Prose begins with a series of words that should end on another row.";
    let code = "let example = A_SINGLE_LINE_OF_CODE_THAT_SHOULD_RETAIN_ITS_TERMINAL_WIDTH;";
    let table = "| A TABLE HEADER THAT SHOULD KEEP THE FULL TERMINAL WIDTH | Column B |";
    let answer = format!(
        "{prose}\n\n\x60\x60\x60rust\n{code}\n\x60\x60\x60\n\n{table}\n| --- | --- |\n| one | two |"
    );
    for (busy, accessible) in [(false, false), (true, false), (false, true)] {
        let workspace = Workspace::new();
        let release = workspace.path("release-side-fixture");
        let mut settings = json!({"disableAgentView":true,"maxProseWidth":40});
        if busy {
            std::fs::write(
                workspace.path("hold.sh"),
                r#"tries=0
while [ ! -f release-side-fixture ] && [ "$tries" -lt 300 ]; do
    sleep .02
    tries=$((tries + 1))
done
printf '%s\n' '{"decision":"block","reason":"Held side fixture finished."}'
"#,
            )
            .unwrap();
            settings["hooks"] = json!({"UserPromptSubmit":[{"hooks":[{"type":"command","command":"sh ./hold.sh"}]}]});
        }
        let server = FakeAnthropic::answering(&[&answer]);
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("TERM", "xterm")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env("CLAUDE_CODE_NO_FLICKER", if busy { "1" } else { "0" })
            .env(
                "CLAUDE_AX_SCREEN_READER",
                if accessible { "1" } else { "0" },
            )
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN");
        let mut steps = VecDeque::new();
        if busy {
            steps.push_back(("Enter send", "Start the held turn.\r"));
        }
        let ready = if accessible { "you: " } else { "Enter send" };
        steps.push_back((
            if busy { "Working · /btw" } else { ready },
            "/btw Explain the example.\r",
        ));
        steps.push_back((table, ""));
        if !accessible {
            steps.push_back(("Esc close", "\x1b"));
        }
        if busy {
            steps.push_back(("Held side fixture finished.", ""));
        }
        steps.push_back((ready, "/exit\r"));
        let output = drive_terminal(
            command,
            &[
                "--model",
                "claude-sonnet-5-5",
                "--trust-project-instructions",
                "--settings",
                &settings.to_string(),
            ],
            true,
            move |screen| {
                let mut consumed = 0;
                while let Some((marker, keys)) = steps.front().copied()
                    && let Some(end) = terminal_prompt(&screen[consumed..], marker)
                {
                    consumed += end;
                    steps.pop_front();
                    if marker == "Esc close" && busy {
                        std::fs::write(&release, "").unwrap();
                    }
                    if !keys.is_empty() {
                        return Some((consumed, keys.into()));
                    }
                }
                (consumed != 0).then_some((consumed, String::new()))
            },
        );
        let (_, screen) = text(&output);
        assert!(
            output.status.success(),
            "busy={busy} accessible={accessible}\n{screen}"
        );
        assert!(
            screen.contains("Prose begins with a series of words that"),
            "{screen}"
        );
        assert!(screen.contains("should end on another row."), "{screen}");
        assert!(!screen.contains(prose), "{screen}");
        assert!(screen.contains(code), "{screen}");
        assert!(screen.contains(table), "{screen}");
        assert_eq!(server.requests().len(), 1);
    }
}

#[test]
fn terminal_progress_uses_the_legacy_default_and_toggles_in_the_same_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path(".claude.json"),
        r#"{"terminalProgressBarEnabled":false}"#,
    )
    .unwrap();
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":r#"printf '%s\n' '{"decision":"block","reason":"Progress fixture blocked the prompt."}'"#
    }]}]}}).to_string();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env("TERM", "xterm")
        .env("TERM_PROGRAM", "ghostty")
        .env("TERM_PROGRAM_VERSION", "1.2.0")
        .env_remove("WT_SESSION")
        .current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--plain",
            "--trust-project-instructions",
            "--settings",
            &hooks,
        ],
        &[
            ("noa-code> ", "Legacy hides the progress bar.\r"),
            ("noa-code> ", "/config terminalProgressBarEnabled=true\r"),
            ("noa-code> ", "The progress bar is enabled.\r"),
            ("noa-code> ", "/config terminalProgressBarEnabled=false\r"),
            ("noa-code> ", "The progress bar is disabled again.\r"),
            ("noa-code> ", "/exit\r"),
        ],
        true,
    );
    let (_, terminal) = text(&output);
    assert!(output.status.success(), "{terminal}");
    let enabled = terminal.find("Set Terminal progress bar to true").unwrap();
    let disabled = terminal.find("Set Terminal progress bar to false").unwrap();
    let active = "\x1b]9;4;3;0\x07";
    let clear = "\x1b]9;4;0;0\x07";
    assert_eq!(terminal.matches(active).count(), 1, "{terminal}");
    assert_eq!(terminal.matches(clear).count(), 1, "{terminal}");
    let started = terminal.find(active).unwrap();
    let cleared = terminal.find(clear).unwrap();
    assert!(
        enabled < started && started < cleared && cleared < disabled,
        "{terminal}"
    );
    assert!(!terminal.contains("\x1b]2;"));
    assert!(!terminal.contains("\x1b]7501;"));
    let saved: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(saved["terminalProgressBarEnabled"], false);
}
