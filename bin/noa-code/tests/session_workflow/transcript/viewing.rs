use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;

#[test]
fn terminal_transcript_remaps_exit_and_keeps_show_all_in_classic_mode() {
    const DETAIL: &str = "Expanded tool output marker";
    for fullscreen in [false, true] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let (mut command, path) = selection_reply(&state, &workspace, "Saved answer");
        command
            .env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" })
            .env("VISUAL", "sh ./editor.sh");
        std::fs::write(
            state.path("keybindings.json"),
            json!({"bindings":[{"context":"Transcript", "bindings":{
                "q":null, "escape":null, "ctrl+c":null, "ctrl+e":null,
                "ctrl+x q":"transcript:exit",
                "ctrl+x t":"transcript:toggleShowAll"
            }}]})
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            workspace.path("editor.sh"),
            r#"set -eu
cp "$1" editor-transcript
printf 'Transcript editor ran\n'
"#,
        )
        .unwrap();
        let mut journal = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        for event in [
            json!({"message":{"role":"assistant","blocks":[
                {"type":"call","id":"transcript-read","name":"read","input":{"path":"sample"}}
            ]},"stop":"tool_use","tracked_tool_batch":true}),
            json!({"tool_dispatch":[0]}),
            json!({"tool_result":{"index":0,"content":format!("{}{DETAIL}", "Long tool result\n".repeat(50)),"error":false}}),
            json!({"tool_results_complete":true}),
        ] {
            writeln!(journal, "{event}").unwrap();
        }
        drop(journal);
        let before = std::fs::read(&path).unwrap();
        let mut steps = vec![("Enter send", "unsent draft\x0f")];
        if fullscreen {
            steps.extend([
                ("Ctrl+O back", "\x05\x18t?"),
                ("{ } jump between prompts", "v"),
                ("Transcript editor ran", ""),
                ("Ctrl+O back", "["),
                (
                    "Transcript written to terminal scrollback",
                    "q\x1b\x03\x18q",
                ),
            ]);
        } else {
            steps.extend([
                ("Ctrl+X T expand tool output", "\x05v\x18t"),
                ("Ctrl+X T collapse tool output", "q\x03\x18q"),
            ]);
        }
        steps.push(("unsent draft", "\x03/exit\r"));
        let output = terminal_sequence_with_stdout(
            command,
            &[
                "--trust-project-instructions",
                "--resume",
                path.to_str().unwrap(),
            ],
            &steps,
            true,
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{fullscreen}: {screen}");
        if fullscreen {
            let (viewer, _) = screen.split_once("Transcript editor ran").unwrap();
            assert!(!viewer.contains(DETAIL), "{viewer}");
            let exported = std::fs::read_to_string(workspace.path("editor-transcript")).unwrap();
            assert!(exported.contains(DETAIL), "{exported}");
            assert!(!exported.contains("unsent draft"), "{exported}");
        } else {
            assert!(!workspace.path("editor-transcript").exists(), "{screen}");
        }
        assert!(screen.contains(DETAIL), "{screen}");
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

#[test]
fn terminal_transcript_scrollback_stays_on_the_main_screen_until_dismissed() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Earlier searchable answer");
    std::fs::write(state.path("settings.json"), r#"{"verbose":false}"#).unwrap();
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let detail = "Hidden detail at the end of tool output";
    let tool_output = format!("{}{detail}", "Beginning of tool output\n".repeat(80));
    for event in [
        json!({"message":{"role":"assistant","blocks":[
            {"type":"call","id":"scrollback-read","name":"read","input":{"path":"sample"}}
        ]},"stop":"tool_use","tracked_tool_batch":true}),
        json!({"tool_dispatch":[0]}),
        json!({"tool_result":{"index":0,"content":tool_output,"error":false}}),
        json!({"tool_results_complete":true}),
    ] {
        writeln!(journal, "{event}").unwrap();
    }
    drop(journal);
    let before = std::fs::read(&path).unwrap();
    let notice = "Transcript written to terminal scrollback";
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "draft for later\x0f"),
            ("Ctrl+O back", "["),
            (notice, "jq"),
            ("draft for later", "\x0f"),
            ("Ctrl+O back", "["),
            (notice, "\x1b"),
            ("draft for later", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let mut copies = screen.split("noa-code conversation\r\n");
    let before_first_copy = copies.next().unwrap();
    assert!(
        before_first_copy
            .trim_end_matches(['\r', '\n'])
            .ends_with("\x1b[?1049l"),
        "{before_first_copy}"
    );
    assert!(!before_first_copy.contains(detail), "{before_first_copy}");
    let (_, viewer) = before_first_copy.rsplit_once("\x1b[?1049h").unwrap();
    assert!(viewer.contains("\x1b[?1000l"), "{viewer}");
    for _ in 0..2 {
        let copy = copies.next().unwrap();
        let (main_screen, returned) = copy.split_once(notice).unwrap();
        assert!(
            main_screen.contains("Earlier searchable answer"),
            "{main_screen}"
        );
        assert!(main_screen.contains(detail), "{main_screen}");
        assert!(!main_screen.contains("\x1b[?1049h"), "{copy}");
        assert!(returned.contains("\x1b[?1049h"), "{returned}");
    }
    assert!(copies.next().is_none());
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn resumed_transcript_uses_the_active_time_format_for_recorded_replies() {
    use noa_code_agent::{MessageLog, RecordedUsage, RequestActivity, Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("clock-transcript.jsonl");
    let mut session = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: true,
            system: "Transcript clock fixture".into(),
            agent: None,
        },
    )
    .unwrap();
    session
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("The original prompt.".into())],
            },
            None,
        )
        .unwrap();
    session
        .record_metered_reply(
            &Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("The saved clock answer.".into())],
            },
            &StopReason::EndTurn,
            RecordedUsage {
                model: Some("claude-sonnet-5-5".into()),
                activity: Some(RequestActivity {
                    id: "00000000000000010000000000000001".into(),
                    unix_seconds: 951_829_500,
                    mcp_servers: None,
                    cache_inputs: None,
                    extensions: None,
                }),
                ..RecordedUsage::default()
            },
            None,
        )
        .unwrap();
    drop(session);
    let original = std::fs::read(&path).unwrap();
    std::fs::write(
        state.path("settings.json"),
        r#"{"timeFormat":"Calendar %Y-%m-%d %H:%M"}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm")
        .env("LC_ALL", "C")
        .env("TZ", "JST-9")
        .env("NOA_TEST_TERMINAL_COLUMNS", "105")
        .env("CLAUDE_CODE_NO_FLICKER", "0");
    let output = terminal_sequence_with_stdout(
        command,
        &["--resume", path.to_str().unwrap()],
        &[
            ("Enter send", "\x0f"),
            ("Calendar 2000-02-29 22:05", ""),
            ("Ctrl+O back", "q"),
            ("Enter send", "/config timeFormat=24-hour-utc\r"),
            ("Set Time format to 24-hour-utc", ""),
            ("Enter send", "\x0f"),
            ("Assistant · claude-sonnet-5-5 · 13:05Z", ""),
            ("Ctrl+O back", "q"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("The saved clock answer."), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[test]
fn terminal_transcript_respects_verbose_settings_and_the_launch_flag() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("conversation.jsonl");
    let marker = "remaining tool text from the saved conversation";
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
                system: String::new(),
                agent: None,
            },
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Read the long file.".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::ToolCall {
                        id: "read-file".into(),
                        name: "read".into(),
                        input: json!({"path":"notes"}),
                    }],
                },
                Message {
                    role: Role::User,
                    blocks: vec![Block::ToolResult {
                        call_id: "read-file".into(),
                        content: format!("{}{marker}", "earlier text\n".repeat(42)),
                        parts: Vec::new(),
                        is_error: false,
                    }],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text("Finished reading.".into())],
                },
            ],
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    std::fs::write(state.path(".claude.json"), r#"{"verbose":true}"#).unwrap();
    for (settings, flag, full) in [
        (json!({}), false, true),
        (json!({"verbose":false}), false, false),
        (json!({"verbose":true}), false, true),
        (json!({"verbose":true,"viewMode":"default"}), false, false),
        (json!({"verbose":false,"viewMode":"verbose"}), false, true),
        (json!({"verbose":false,"viewMode":"default"}), true, true),
    ] {
        std::fs::write(state.path("settings.json"), settings.to_string()).unwrap();
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        let mut args = vec![
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ];
        args.extend(flag.then_some("--verbose"));
        let result = terminal_sequence_with_stdout(
            command,
            &args,
            &[
                ("Enter send", "\x0f"),
                ("Ctrl+O back", "q"),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&result);
        assert!(result.status.success(), "{screen}");
        assert_eq!(screen.contains(marker), full, "{settings}\n{screen}");
    }
}

#[test]
fn terminal_external_editor_uses_saved_reply_context_and_submits_only_the_draft() {
    for (renderer, mode, ready) in [
        ("classic", None, "Enter send"),
        ("fullscreen", None, "Enter send"),
        ("classic", Some("--plain"), "noa-code> "),
        ("classic", Some("--ax-screen-reader"), "you: "),
    ] {
        let workspace = Workspace::new();
        let state = Workspace::new();
        let session = workspace.path("editor.jsonl");
        save_focus_fixture(&session, &workspace);
        let reply = (1..=55)
            .map(|index| format!("reference-line-{index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut log = std::fs::OpenOptions::new()
            .append(true)
            .open(&session)
            .unwrap();
        for marker in [
            json!({"message":{"role":"user","blocks":[{"type":"text","text":"Explain this"}]}}),
            json!({"message":{"role":"assistant","blocks":[{"type":"text","text":reply}]},"stop":"end_turn"}),
        ] {
            writeln!(log, "{marker}").unwrap();
        }
        drop(log);
        std::fs::write(
            workspace.path("edit.sh"),
            r#"set -eu
if [ ! -f opened-once ]; then
    test "$(cat "$1")" = before-config
    touch opened-once
    printf 'first edit' > "$1"
else
    grep -Fxq '# … (earlier output truncated)' "$1"
    grep -Fxq '# reference-line-06' "$1"
    grep -Fxq '# reference-line-55' "$1"
    if grep -Fq 'reference-line-05' "$1"; then exit 1; fi
    test "$(tail -n 1 "$1")" = after-config
    sed '/^# Write your reply below$/q' "$1" > edited-buffer
    printf '\n# My Markdown heading\nEdited message' >> edited-buffer
    cat edited-buffer > "$1"
fi
"#,
        )
        .unwrap();
        let mut command = diff_panel_command(&workspace, &state);
        command
            .env_remove("CLAUDE_CODE_NO_FLICKER")
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env_remove("TERM_PROGRAM")
            .env("VISUAL", "sh ./edit.sh");
        let settings = json!({"tui":renderer, "externalEditorContext":true}).to_string();
        let mut args = vec![
            "--trust-project-instructions",
            "--settings",
            &settings,
            "--resume",
            session.to_str().unwrap(),
        ];
        args.extend(mode);
        let mut stage = 0;
        let output = drive_terminal(command, &args, true, move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, ready)?, "before-config\x07"),
                1 => (
                    terminal_prompt(screen, "first edit")?,
                    "\x03/config externalEditorContext=true\r",
                ),
                2 => {
                    let saved = terminal_prompt(
                        screen,
                        "Set Show last response in external editor to true",
                    )?;
                    (
                        saved + terminal_prompt(&screen[saved..], ready)?,
                        "after-config\x18\x05",
                    )
                }
                3 => (terminal_prompt(screen, "# My Markdown heading")?, "\r"),
                4 => {
                    let failed = terminal_prompt(screen, "Model request failed")?;
                    (
                        failed + terminal_prompt(&screen[failed..], ready)?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        });
        let screen = text(&output).1;
        assert!(
            output.status.code().is_some(),
            "{renderer} {mode:?}: {screen}"
        );
        let global: Value =
            serde_json::from_slice(&std::fs::read(state.path(".claude.json")).unwrap()).unwrap();
        assert_eq!(global["externalEditorContext"], true);
        let journal = noa_code_agent::Session::read(&session).unwrap();
        let last = journal
            .messages
            .iter()
            .rfind(|message| message.has_user_input())
            .unwrap();
        let text = noa_code_agent::response_text(&last.blocks);
        assert!(
            text.ends_with("# My Markdown heading\nEdited message"),
            "{screen}"
        );
        assert!(!text.contains("reference-line-"), "{screen}");
    }
}
