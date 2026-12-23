use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;

pub(super) fn renderer_mouse_fixture(
    disable_mouse: bool,
    disable_clicks: bool,
    speed: &str,
    notches: usize,
    expected: &'static str,
) {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let path = state.path("mouse.jsonl");
    save_scroll_fixture(&path, &workspace);
    let before = std::fs::read(&path).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env("CLAUDE_CODE_SCROLL_SPEED", speed)
        .env(
            "CLAUDE_CODE_DISABLE_MOUSE",
            if disable_mouse { "1" } else { "0" },
        )
        .env(
            "CLAUDE_CODE_DISABLE_MOUSE_CLICKS",
            if disable_clicks { "1" } else { "0" },
        )
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm");
    let mut steps = VecDeque::from([("Scrollable Response 12", "Enter send", "ab界cd".to_owned())]);
    if !disable_mouse {
        steps.push_back(("› ab界cd", "Enter send", "\x1b[<64;8;5M".repeat(notches)));
        let down = if disable_clicks {
            "\x1b[<65;8;5M".repeat(notches)
        } else {
            "\x1b[<0;3;18M\x1b[<0;3;18m".to_owned()
        };
        steps.push_back(("Earlier prompt", "Enter send", down));
        steps.push_back((
            "Scrollable Response 12",
            "Enter send",
            "\x1b[<0;7;20M\x1b[<0;7;20mX".into(),
        ));
        steps.push_back((expected, "Enter send", "\x0f".into()));
        steps.push_back((
            "Scrollable Response 12",
            "Ctrl+O back",
            "\x1b[<64;8;5M".repeat(notches),
        ));
        steps.push_back(("Earlier prompt", "Ctrl+O back", "q".into()));
    } else {
        steps.push_back((
            "› ab界cd",
            "Enter send",
            "\x1b[<0;7;20M\x1b[<0;7;20mX".into(),
        ));
    }
    steps.push_back((expected, "Enter send", "\x03\x04\x04".into()));
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, ready, _) = steps.front()?;
            if *marker == "Earlier prompt" && *ready == "Enter send" {
                terminal_prompt(screen, "Jump to bottom")?;
            }
            let end = terminal_prompt(screen, marker)?;
            let ready = terminal_prompt(&screen[end..], ready)?;
            Some((end + ready, steps.pop_front()?.2))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(screen.contains("\x1b[?1006h"), !disable_mouse, "{screen}");
    assert_eq!(screen.contains("\x1b[?1006l"), !disable_mouse, "{screen}");
    assert_eq!(
        screen.contains("\x1b[?1002h"),
        !disable_mouse && !disable_clicks,
        "{screen}"
    );
    assert!(!screen.contains("\x1b[?1003h"), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

pub(super) fn save_scroll_fixture(path: &Path, workspace: &Workspace) {
    save_focus_fixture(path, workspace);
    let mut history = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    for number in 1..=12 {
        for (role, marker) in [("user", "Question"), ("assistant", "Response")] {
            let record = json!({
                "message": {"role": role, "blocks": [
                    {"type":"text","text":format!("Scrollable {marker} {number:02}")}
                ]}
            });
            writeln!(history, "{record}").unwrap();
        }
    }
}
