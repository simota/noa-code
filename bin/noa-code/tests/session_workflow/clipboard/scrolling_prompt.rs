use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::with_clipboard_fixture;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn terminal_word_shortcuts_edit_path_segments_and_yank_the_cut_text() {
    for (mode, ready) in [
        (None, "Enter send"),
        (Some("--plain"), "noa-code> "),
        (Some("--ax-screen-reader"), "you: "),
    ] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let id = "e6247f09-19ad-4425-8415-a5b471f6bdd6";
        let mut command = diff_panel_command(&workspace, &state);
        command
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0");
        let args = ["--session-id", id, "--trust-project-instructions"]
            .into_iter()
            .chain(mode)
            .collect::<Vec<_>>();
        let mut sent = false;
        let output = drive_terminal(command, &args, true, move |screen| {
            if !sent {
                let end = terminal_prompt(screen, ready)?;
                sent = true;
                return Some((
                    end,
                    "Inspect src/utils/foo.ts\x1b[127;5u\x1b\x7f\x19\x1bb\x1bb\x1bf\x1bd-fixedX\x08\x19\r".into(),
                ));
            }
            let failed = terminal_prompt(screen, "Model request failed")?;
            let end = failed + terminal_prompt(&screen[failed..], ready)?;
            Some((end, "/exit\r".into()))
        });
        let screen = text(&output).1;
        assert!(output.status.code().is_some(), "{mode:?}: {screen}");
        let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
        let session = noa_code_agent::Session::read(&path).unwrap();
        assert_eq!(
            session.task_inputs.iter().flatten().next().unwrap().text,
            "Inspect src/utils/foo-fixed.ts",
            "{mode:?}: {screen}"
        );
    }
}

#[test]
fn scrolling_prompt_cut_and_yank_follow_the_cursor_and_keep_images() {
    use noa_code_core::Block;

    for (mode, prefix) in [("--plain", "noa-code> "), ("--ax-screen-reader", "you: ")] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let id = "286715fb-4698-41e3-89ff-adede1ab2075";
        let mut command = diff_panel_command(&workspace, &state);
        command.env("CLAUDE_AX_STARTUP_QUIET_MS", "0");
        let image = with_clipboard_fixture(&mut command, &state);
        let cursor = format!("\x1b[{}G", prefix.len() + 3);
        let moved = format!("{prefix}前 suffix{cursor}");
        let mut stage = 0;
        let output = drive_terminal(
            command,
            &[
                mode,
                "--session-id",
                id,
                "--trust-project-instructions",
                "--model",
                "sonnet",
            ],
            true,
            move |screen| {
                let (end, keys) = match stage {
                    0 => (terminal_prompt(screen, prefix)?, "前X suffix\x01\x1b[C\x04"),
                    1 => (
                        terminal_prompt(screen, &moved)?,
                        "\x0b\x16\x19\x1b\ralpha src/utils/foo.ts\x17!\x17Keep \x19\x1by\x15\x15\x19\r",
                    ),
                    2 => {
                        let failed = terminal_prompt(screen, "Model request failed")?;
                        (
                            failed + terminal_prompt(&screen[failed..], prefix)?,
                            "/exit\r",
                        )
                    }
                    _ => return None,
                };
                stage += 1;
                Some((end, keys.to_owned()))
            },
        );
        let screen = text(&output).1;
        assert!(output.status.code().is_some(), "{mode}: {screen}");
        assert!(!screen.contains("\x1b[?1049h"), "{mode}: {screen}");
        let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
        let saved = noa_code_agent::Session::read(&path).unwrap();
        let blocks = &saved
            .messages
            .iter()
            .find(|message| message.has_user_input())
            .unwrap()
            .blocks;
        assert!(matches!(&blocks[blocks.len() - 3], Block::Text(text) if text.ends_with("前")));
        assert_eq!(blocks[blocks.len() - 2], Block::Image(image));
        assert_eq!(
            blocks[blocks.len() - 1],
            Block::Text(" suffix\nalpha Keep src/utils/foo.ts".into())
        );
    }
}

#[test]
fn plain_clipboard_can_recall_and_resubmit_an_image_queued_during_a_turn() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2053";
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command",
        "command":"cat >/dev/null; if [ ! -f next-turn ]; then i=0; while [ ! -f next-turn ] && [ \"$i\" -lt 250 ]; do sleep 0.02; i=$((i + 1)); done; printf '%s\\n' '{\"decision\":\"block\",\"reason\":\"Release the queued image\"}'; fi",
    }]}]}}).to_string();
    let mut command = diff_panel_command(&workspace, &state);
    let image = with_clipboard_fixture(&mut command, &state);
    let release = workspace.path("next-turn");
    let mut stage = 0;
    let mut released = false;
    let output = drive_terminal(
        command,
        &[
            "--plain",
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "noa-code> ")?, "First turn\r"),
                1 => {
                    let left = terminal_prompt(screen, "\x1b[?2004l")?;
                    (
                        left + terminal_prompt(&screen[left..], "\x1b[?2004h")?,
                        "Inspect \x16\x17now \x19 tail\x12First",
                    )
                }
                2 => (
                    terminal_prompt(screen, "History search [First] · Ctrl+R older")?,
                    "\x03\r",
                ),
                3 => (
                    terminal_prompt(screen, "Queued: Inspect now [Image #1] tail")?,
                    "\x1b[A",
                ),
                4 => (
                    terminal_prompt(screen, "Queued input returned to the draft.")?,
                    " edited\r",
                ),
                5 => {
                    if !released {
                        terminal_prompt(screen, "Queued: Inspect now [Image #1] tail edited")?;
                        std::fs::write(&release, "").unwrap();
                        released = true;
                    }
                    let failed = terminal_prompt(screen, "noa-code: Model request failed")?;
                    (
                        failed + terminal_prompt(&screen[failed..], "noa-code> ")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.to_owned()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let messages = saved
        .messages
        .iter()
        .filter(|message| message.has_user_input())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 1, "{screen}");
    let blocks = &messages[0].blocks;
    assert!(
        matches!(&blocks[blocks.len() - 3], Block::Text(text) if text.ends_with("Inspect now "))
    );
    assert_eq!(blocks[blocks.len() - 2], Block::Image(image));
    assert_eq!(blocks[blocks.len() - 1], Block::Text(" tail edited".into()));
}

#[test]
fn scrolling_prompt_external_editor_restores_input_after_cancel_and_save() {
    for (mode, prefix, stdout_terminal) in [
        ("--plain", "noa-code> ", true),
        ("--ax-screen-reader", "you: ", false),
    ] {
        let workspace = Workspace::new();
        let state = Workspace::new();
        let mut command = diff_panel_command(&workspace, &state);
        command
            .env("VISUAL", "sh ./edit.sh")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env_remove("TERM_PROGRAM");
        std::fs::write(
            workspace.path("edit.sh"),
            r#"test -t 1 || exit 1
stty -a | grep -Eq '(^|[[:space:];])icanon([[:space:];]|$)' || exit 1
test "$(cat "$1")" = draft-before-edit || exit 1
if [ ! -f cancelled ]; then
    touch cancelled
    printf discarded > "$1"
    exit 1
fi
printf '%s' '!printf edited > result' > "$1"
"#,
        )
        .unwrap();
        let mut stage = 0;
        let output = drive_terminal(
            command,
            &[
                mode,
                "--trust-project-instructions",
                "--settings",
                r#"{"respondToBashCommands":false}"#,
            ],
            stdout_terminal,
            move |screen| {
                let (end, keys) = match stage {
                    0 => (terminal_prompt(screen, prefix)?, "draft-before-edit\x07"),
                    1 => {
                        let error = terminal_prompt(
                            screen,
                            "The draft editor did not complete successfully.",
                        )?;
                        (
                            error + terminal_prompt(&screen[error..], "draft-before-edit")?,
                            "\x18\x05",
                        )
                    }
                    2 => (terminal_prompt(screen, "printf edited > result")?, "\r"),
                    3 => (terminal_prompt(screen, prefix)?, "/exit\r"),
                    _ => return None,
                };
                stage += 1;
                Some((end, keys.into()))
            },
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{mode}: {screen}");
        assert!(workspace.path("cancelled").is_file(), "{mode}: {screen}");
        assert_eq!(
            std::fs::read_to_string(workspace.path("result")).unwrap(),
            "edited"
        );
    }
}

#[test]
fn scrolling_working_prompt_queues_the_externally_edited_image_draft() {
    use noa_code_core::Block;

    let workspace = Workspace::new();
    let state = Workspace::new();
    let id = "65f7dc92-2793-4c53-8aeb-2ad900f35452";
    let release = workspace.path("send-queued");
    std::fs::write(
        workspace.path("hook.sh"),
        r#"cat >/dev/null
if [ ! -f send-queued ]; then
    i=0
    while [ ! -f send-queued ] && [ "$i" -lt 250 ]; do
        sleep 0.02
        i=$((i + 1))
    done
    printf '%s\n' '{"decision":"block","reason":"Release the external edit"}'
fi
"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("edit.sh"),
        r#"stty -a | grep -Eq '(^|[[:space:];])icanon([[:space:];]|$)' || exit 1
test "$(cat "$1")" = 'Inspect [Image #1]' || exit 1
printf 'Edited [Image #1]\nsecond line' > "$1"
printf 'editor saved\n'
"#,
    )
    .unwrap();
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[
        {"type":"command","command":"sh ./hook.sh"}
    ]}]}})
    .to_string();
    let mut command = diff_panel_command(&workspace, &state);
    command.env("VISUAL", "sh ./edit.sh");
    let image = with_clipboard_fixture(&mut command, &state);
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &[
            "--plain",
            "--session-id",
            id,
            "--trust-project-instructions",
            "--settings",
            &hooks,
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "noa-code> ")?, "First turn\r"),
                1 => {
                    let left = terminal_prompt(screen, "\x1b[?2004l")?;
                    (
                        left + terminal_prompt(&screen[left..], "\x1b[?2004h")?,
                        "Inspect \x16\x07",
                    )
                }
                2 => {
                    let saved = terminal_prompt(screen, "editor saved")?;
                    (
                        saved + terminal_prompt(&screen[saved..], "\x1b[?2004h")?,
                        "\x1b[200~ and pasted\x1b[201~\r",
                    )
                }
                3 => {
                    let queued = terminal_prompt(screen, "Queued: Edited [Image #1]")?;
                    std::fs::write(&release, "").unwrap();
                    (queued, "")
                }
                4 => {
                    let failed = terminal_prompt(screen, "noa-code: Model request failed")?;
                    (
                        failed + terminal_prompt(&screen[failed..], "noa-code> ")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let blocks = &saved
        .messages
        .iter()
        .find(|message| message.has_user_input())
        .unwrap()
        .blocks;
    assert!(matches!(&blocks[blocks.len() - 3], Block::Text(text) if text.ends_with("Edited ")));
    assert_eq!(blocks[blocks.len() - 2], Block::Image(image));
    assert_eq!(
        blocks[blocks.len() - 1],
        Block::Text("\nsecond line and pasted".into())
    );
}

#[test]
fn scrolling_prompt_stash_restores_shell_input_without_clipboard_support() {
    for (mode, prefix) in [("--plain", "noa-code> "), ("--ax-screen-reader", "you: ")] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let mut command = diff_panel_command(&workspace, &state);
        command
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
            .env_remove("TERM_PROGRAM");
        let mut input = [
            (
                prefix,
                "!printf '%s' '\x1b[200~pasted-値\x1b[201~' > restored && printf 'shell %s\\n' complete\x13",
            ),
            ("Draft stashed", "\x13"),
            ("Draft restored", "\r"),
        ]
        .into_iter()
        .peekable();
        let output = drive_terminal(
            command,
            &[
                mode,
                "--trust-project-instructions",
                "--settings",
                r#"{"respondToBashCommands":false}"#,
            ],
            true,
            move |screen| {
                if let Some((prompt, _)) = input.peek() {
                    let end = terminal_prompt(screen, prompt)?;
                    return Some((end, input.next().unwrap().1.to_owned()));
                }
                let done = terminal_prompt(screen, "shell complete")?;
                let end = done + terminal_prompt(&screen[done..], prefix)?;
                Some((end, "/exit\r".into()))
            },
        );
        let screen = text(&output).1;
        assert!(screen.contains("Draft stashed"), "{mode}: {screen}");
        assert!(screen.contains("Draft restored"), "{mode}: {screen}");
        assert!(output.status.success(), "{mode}: {screen}");
        assert_eq!(
            std::fs::read_to_string(workspace.path("restored")).unwrap(),
            "pasted-値"
        );
    }
}

#[test]
fn scrolling_prompt_stash_keeps_working_clipboard_draft_for_the_next_prompt() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2056";
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command",
        "command":"cat >/dev/null; if [ ! -f next-turn ]; then i=0; while [ ! -f next-turn ] && [ \"$i\" -lt 250 ]; do sleep 0.02; i=$((i + 1)); done; printf '%s\\n' '{\"decision\":\"block\",\"reason\":\"First prompt blocked by fixture\"}'; fi",
    }]}]}}).to_string();
    let mut command = diff_panel_command(&workspace, &state);
    command.env("CLAUDE_AX_STARTUP_QUIET_MS", "0");
    let image = with_clipboard_fixture(&mut command, &state);
    let release = workspace.path("next-turn");
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &[
            "--ax-screen-reader",
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "you: ")?, "First turn\r"),
                1 => {
                    let left = terminal_prompt(screen, "\x1b[?2004l")?;
                    (
                        left + terminal_prompt(&screen[left..], "\x1b[?2004h")?,
                        "Inspect\t\x16\x1b[200~ tail\x1b[201~\x13",
                    )
                }
                2 => {
                    let end = terminal_prompt(screen, "Draft stashed")?;
                    std::fs::write(&release, "").unwrap();
                    (end, "")
                }
                3 => (terminal_prompt(screen, "you: ")?, "\x13"),
                4 => (terminal_prompt(screen, "Draft restored")?, " edited\r"),
                5 => {
                    let failed = terminal_prompt(screen, "Model request failed")?;
                    (
                        failed + terminal_prompt(&screen[failed..], "you: ")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.to_owned()))
        },
    );
    let screen = text(&output).1;
    assert!(screen.contains("Draft stashed"), "{screen}");
    assert!(screen.contains("Draft restored"), "{screen}");
    assert!(output.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let messages = saved
        .messages
        .iter()
        .filter(|message| message.has_user_input())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 1, "{screen}");
    let blocks = &messages[0].blocks;
    assert!(matches!(&blocks[blocks.len() - 3], Block::Text(text) if text.ends_with("Inspect\t")));
    assert_eq!(blocks[blocks.len() - 2], Block::Image(image));
    assert_eq!(blocks[blocks.len() - 1], Block::Text(" tail edited".into()));
}
