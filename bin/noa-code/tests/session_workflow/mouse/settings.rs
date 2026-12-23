use super::support::renderer_mouse_fixture;
use super::support::save_scroll_fixture;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::Value;

#[test]
fn terminal_renderer_mouse_drag_and_control_c_keep_the_working_turn_running() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("mouse-selection-working.jsonl");
    save_focus_fixture(&path, &workspace);
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
            "--settings",
            &hooks,
            "Hold this turn",
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => {
                    let end = terminal_prompt(screen, "Working · /btw")?;
                    let row = transcript_row(&screen[..end], "Latest final answer")?;
                    (
                        end,
                        format!("\x1b[<0;1;{row}M\x1b[<32;6;{row}M\x1b[<0;6;{row}m"),
                    )
                }
                1 => (
                    terminal_prompt(screen, "\x1b]52;c;TGF0ZXN0\x07")?,
                    "\x03".to_owned(),
                ),
                2 => {
                    let end = terminal_prompt(screen, "\x1b]52;c;TGF0ZXN0\x07")?;
                    assert!(!finished.exists());
                    std::fs::write(&release, "").unwrap();
                    (end, String::new())
                }
                3 => {
                    let end = terminal_prompt(screen, "The worker completed its hook.")?;
                    (
                        end + terminal_prompt(&screen[end..], "Enter send")?,
                        "/exit\r".to_owned(),
                    )
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        screen.matches("\x1b]52;c;TGF0ZXN0\x07").count(),
        2,
        "{screen}"
    );
    assert!(
        screen.contains("The worker completed its hook."),
        "{screen}"
    );
}

#[test]
fn terminal_renderer_mouse_can_scroll_with_clicks_disabled() {
    renderer_mouse_fixture(false, true, "3", 30, "ab界cdX");
}

#[test]
fn terminal_renderer_mouse_can_leave_the_terminal_in_control() {
    renderer_mouse_fixture(true, true, "1", 0, "ab界cdX");
}

#[test]
fn terminal_scroll_speed_previews_saves_and_resets_the_user_setting() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let config = state.path("settings.json");
    std::fs::write(
        &config,
        r#"{"env":{"CLAUDE_CODE_SCROLL_SPEED":"2","OTHER_FIXTURE_SETTING":"keep"}}"#,
    )
    .unwrap();
    let path = state.path("scroll-speed.jsonl");
    save_scroll_fixture(&path, &workspace);
    let before = std::fs::read(&path).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("CLAUDE_CODE_NO_FLICKER", "1")
            .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_SCROLL_SPEED")
            .env_remove("TERM_PROGRAM")
            .env_remove("TERMINAL_EMULATOR")
            .env("TERM", "xterm");
        command
    };
    let args = [
        "--trust-project-instructions",
        "--resume",
        path.to_str().unwrap(),
    ];
    let saved = terminal_sequence_with_stdout(
        command(),
        &args,
        &[
            ("Enter send", "/scroll-speed\r"),
            ("Scroll speed · 2 lines per notch", "\x1b[C"),
            ("Scroll speed · 3 lines per notch", "\x1b[<64;8;5M"),
            ("Scroll speed · 3 lines per notch", "\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&saved).1;
    assert!(saved.status.success(), "{screen}");
    let positions: Vec<_> = screen
        .match_indices("Scroll speed · 3 lines per notch · ")
        .map(|(index, prefix)| {
            let after = &screen[index + prefix.len()..];
            after.split_once('–').unwrap().0.parse::<usize>().unwrap()
        })
        .collect();
    assert_eq!(positions[0] - positions[1], 3, "{screen}");
    let read_config = || serde_json::from_slice::<Value>(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(read_config()["env"]["CLAUDE_CODE_SCROLL_SPEED"], "3");

    let reset = terminal_sequence_with_stdout(
        command(),
        &args,
        &[
            ("Enter send", "/scroll-speed\r"),
            ("Scroll speed · 3 lines per notch", "\x1b[D\x1b"),
            ("Enter send", "/scroll-speed\r"),
            ("Scroll speed · 3 lines per notch", "r"),
            ("Scroll speed · Auto (3 lines per notch)", "\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    assert!(reset.status.success(), "{}", text(&reset).1);
    let settings = read_config();
    assert!(settings["env"].get("CLAUDE_CODE_SCROLL_SPEED").is_none());
    assert_eq!(settings["env"]["OTHER_FIXTURE_SETTING"], "keep");
    assert_eq!(std::fs::read(path).unwrap(), before);
}
