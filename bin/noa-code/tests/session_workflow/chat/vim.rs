use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn terminal_vim_editor_changes_saved_draft_in_classic_and_fullscreen() {
    for fullscreen in [false, true] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let (mut command, path) = selection_reply(&state, &workspace, "Saved answer");
        command
            .env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" })
            .env("VISUAL", "sh ./editor.sh");
        std::fs::write(
            state.path("settings.json"),
            r#"{"editorMode":"vim","vimInsertModeRemaps":{"jj":"<Esc>"}}"#,
        )
        .unwrap();
        std::fs::write(
            workspace.path("editor.sh"),
            "cp \"$1\" captured-draft\nprintf 'Draft captured\\n'\n",
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut stage = 0;
        let output = drive_terminal(
            command,
            &[
                "--trust-project-instructions",
                "--resume",
                path.to_str().unwrap(),
            ],
            true,
            move |screen| {
                let (end, keys) = match stage {
                    0 => (
                        terminal_prompt(screen, "Enter send")?,
                        "alpha beta gammajj0dwA donejj",
                    ),
                    1 => (terminal_prompt(screen, "beta gamma done")?, "0x.\x07"),
                    2 => {
                        let captured = terminal_prompt(screen, "Draft captured")?;
                        (
                            captured + terminal_prompt(&screen[captured..], "Vim NORMAL")?,
                            "\x03",
                        )
                    }
                    3 => (terminal_prompt(screen, "› \r\n")?, "i/exit\r"),
                    _ => return None,
                };
                stage += 1;
                Some((end, keys.into()))
            },
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{fullscreen}: {screen}");
        assert_eq!(
            std::fs::read_to_string(workspace.path("captured-draft")).unwrap(),
            "ta gamma done"
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

#[test]
fn working_prompt_queues_the_draft_edited_in_vim_mode() {
    for plain in [false, true] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let release = workspace.path("work-release");
        std::fs::write(
            workspace.path("hook.sh"),
            r#"cat >/dev/null
if [ ! -f work-release ]; then
    while [ ! -f work-release ]; do sleep 0.02; done
    printf '%s\n' '{"decision":"block","reason":"Release queued prompt"}'
fi
"#,
        )
        .unwrap();
        let settings = json!({
            "editorMode":"vim",
            "vimInsertModeRemaps":{"jj":"<Esc>"},
            "hooks":{"UserPromptSubmit":[{"hooks":[
                {"type":"command","command":"sh ./hook.sh","timeout":5}
            ]}]}
        })
        .to_string();
        let mut arguments = vec![
            "--trust-project-instructions",
            "--settings",
            settings.as_str(),
        ];
        if plain {
            arguments.push("--plain");
        }
        let prefix = if plain { "noa-code> " } else { "Enter send" };
        let mut stage = 0;
        let output = drive_terminal(
            diff_panel_command(&workspace, &state),
            &arguments,
            true,
            move |screen| {
                let (end, keys) = match stage {
                    0 => (terminal_prompt(screen, prefix)?, "Start held turn\r"),
                    1 => {
                        let left = terminal_prompt(screen, "\x1b[?2004l")?;
                        let entered = left + terminal_prompt(&screen[left..], "\x1b[?2004h")?;
                        (entered, "alpha beta gammajj0dw\r")
                    }
                    2 => {
                        let queued = terminal_prompt(screen, "Queued: beta gamma")?;
                        std::fs::write(&release, "").unwrap();
                        (queued, "")
                    }
                    3 => {
                        let failure = terminal_prompt(
                            screen,
                            if plain {
                                "noa-code: Model request failed"
                            } else {
                                "Failed  Model request failed"
                            },
                        )?;
                        let idle = failure + terminal_prompt(&screen[failure..], prefix)?;
                        (idle, "i/exit\r")
                    }
                    _ => return None,
                };
                stage += 1;
                Some((end, keys.into()))
            },
        );
        let screen = text(&output).1;
        assert_eq!(output.status.code(), Some(1), "{plain}: {screen}");
        assert!(screen.contains("Queued: beta gamma"), "{plain}: {screen}");
    }
}
