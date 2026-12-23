use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::with_clipboard_fixture;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;

#[test]
fn plain_clear_allocates_a_new_session_after_an_initial_local_save() {
    use noa_code_agent::Session;

    for (first, startup_shell) in [("!printf one > original", true), ("/color cyan", false)] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let id = "286715fb-4698-41e3-89ff-adede1ab2082";
        let mut args = vec![
            "--plain",
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ];
        if startup_shell {
            args.extend(["--", first]);
        }
        let mut stage = usize::from(startup_shell);
        let output = drive_terminal(
            diff_panel_command(&workspace, &state),
            &args,
            true,
            move |screen| {
                let answer = match stage {
                    0 => (terminal_prompt(screen, "noa-code> ")?, "/color cyan\r"),
                    1 => (terminal_prompt(screen, "noa-code> ")?, "/clear Archived\r"),
                    2 => {
                        let cleared = terminal_prompt(screen, "Started a new conversation.")?;
                        (
                            cleared + terminal_prompt(&screen[cleared..], "noa-code> ")?,
                            "!printf two > second\r",
                        )
                    }
                    3 => (terminal_prompt(screen, "noa-code> ")?, "/exit\r"),
                    _ => return None,
                };
                stage += 1;
                Some((answer.0, answer.1.to_owned()))
            },
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{first}: {screen}");
        assert_eq!(std::fs::read(workspace.path("second")).unwrap(), b"two");
        let sessions = state.path("noa-code/sessions");
        let original = Session::read(&sessions.join(id).join("interactive.jsonl")).unwrap();
        assert_eq!(original.name.as_deref(), Some("Archived"));
        if startup_shell {
            assert_eq!(std::fs::read(workspace.path("original")).unwrap(), b"one");
            assert!(
                original
                    .task_inputs
                    .iter()
                    .flatten()
                    .any(|input| input.text == "! printf one > original")
            );
        } else {
            assert_eq!(original.context.color.as_deref(), Some("cyan"));
        }
        let mut others = std::fs::read_dir(sessions)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name() != id);
        let next = Session::read(&others.next().unwrap().path().join("interactive.jsonl")).unwrap();
        assert!(others.next().is_none());
        assert!(
            next.task_inputs
                .iter()
                .flatten()
                .any(|input| input.text == "! printf two > second")
        );
    }
}

#[test]
fn scrolling_prompt_history_restores_images_on_resume_and_from_saved_sessions() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2080";
    let mut command = diff_panel_command(&workspace, &state);
    let image = with_clipboard_fixture(&mut command, &state);
    let after_failure = |screen: &[u8], prefix: &str| {
        let failed = terminal_prompt(screen, "Model request failed")?;
        Some(failed + terminal_prompt(&screen[failed..], prefix)?)
    };
    let mut first_sent = false;
    let first = drive_terminal(
        command,
        &[
            "--plain",
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        true,
        move |screen| {
            if first_sent {
                Some((after_failure(screen, "noa-code> ")?, "/exit\r".into()))
            } else {
                let end = terminal_prompt(screen, "noa-code> ")?;
                first_sent = true;
                Some((end, "Inspect [Image #1] \x16 trailing\x16\r".into()))
            }
        },
    );
    assert!(first.status.code().is_some(), "{}", text(&first).1);

    let mut command = diff_panel_command(&workspace, &state);
    command.env("CLAUDE_AX_STARTUP_QUIET_MS", "0");
    let mut stage = 0;
    let resumed = drive_terminal(
        command,
        &[
            "--ax-screen-reader",
            "--resume",
            id,
            "--trust-project-instructions",
        ],
        true,
        move |screen| {
            let answer = match stage {
                0 => (terminal_prompt(screen, "you: ")?, "draft\x10"),
                1 => (
                    terminal_prompt(
                        screen,
                        "you: Inspect [Image #1] [Image #1] trailing[Image #2]",
                    )?,
                    "\x0e",
                ),
                2 => (terminal_prompt(screen, "you: draft")?, "\x03\x12Inspect"),
                3 => (terminal_prompt(screen, "History search [Inspect]")?, "\t"),
                4 => (
                    terminal_prompt(
                        screen,
                        "you: Inspect [Image #1] [Image #1] trailing[Image #2]",
                    )?,
                    "\x7f restored\r",
                ),
                5 => (after_failure(screen, "you: ")?, "\x12restored"),
                6 => (terminal_prompt(screen, "History search [restored]")?, "\r"),
                7 => (after_failure(screen, "you: ")?, "/exit\r"),
                _ => return None,
            };
            stage += 1;
            Some((answer.0, answer.1.to_owned()))
        },
    );
    let screen = text(&resumed).1;
    assert!(resumed.status.code().is_some(), "{screen}");
    assert!(!screen.contains("\x1b[?1049h"), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let prompts: Vec<_> = saved
        .messages
        .iter()
        .filter(|message| message.has_user_input())
        .collect();
    assert_eq!(prompts.len(), 3, "{screen}");
    for prompt in &prompts[1..] {
        assert_eq!(
            prompt.blocks,
            [
                Block::Text("Inspect [Image #1] ".into()),
                Block::Image(image.clone()),
                Block::Text(" trailing restored".into()),
            ],
            "{screen}"
        );
    }

    let next_id = "286715fb-4698-41e3-89ff-adede1ab2081";
    let mut stage = 0;
    let searched = drive_terminal(
        diff_panel_command(&workspace, &state),
        &[
            "--plain",
            "--session-id",
            next_id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        true,
        move |screen| {
            let answer = match stage {
                0 => (terminal_prompt(screen, "noa-code> ")?, "\x12restored"),
                1 => (terminal_prompt(screen, "History search [restored]")?, "\t"),
                2 => (
                    terminal_prompt(
                        screen,
                        "noa-code> Inspect [Image #1] [Image #1] trailing restored",
                    )?,
                    " from archive\r",
                ),
                3 => (after_failure(screen, "noa-code> ")?, "/exit\r"),
                _ => return None,
            };
            stage += 1;
            Some((answer.0, answer.1.to_owned()))
        },
    );
    let screen = text(&searched).1;
    assert!(searched.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{next_id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let prompt = saved
        .messages
        .iter()
        .find(|message| message.has_user_input())
        .unwrap();
    assert!(
        matches!(prompt.blocks.as_slice(), [Block::Text(prefix), Block::Image(restored), Block::Text(tail)]
            if prefix.ends_with("Inspect [Image #1] ") && *restored == image && tail == " trailing restored from archive"),
        "{screen}"
    );
}
