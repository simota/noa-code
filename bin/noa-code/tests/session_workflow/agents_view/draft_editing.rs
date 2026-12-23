use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Output;
use std::time::{Duration, Instant};

#[test]
fn agents_view_reorders_visible_sessions_and_remembers_their_positions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let other = workspace.path("other");
    std::fs::create_dir(&other).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    for (name, cwd) in [
        ("Order Amber", &workspace.0),
        ("Keep Quartz", &other),
        ("Order Cedar", &workspace.0),
    ] {
        let output = command()
            .args(["--bg", "--exec", "--name", name, "--", "true"])
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let output = command()
            .args(["agents", "--all", "--json"])
            .output()
            .unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        if rows.len() == 3 && rows.iter().all(|row| row["state"] == "done") {
            break;
        }
        assert!(Instant::now() < deadline, "shell fixtures did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
    let reordered = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "n:Order"),
            ("New task › n:Order", "\x1b[B"),
            ("New task › n:Order", "\x1b[1;2A"),
            ("New task › n:Order", "\x03"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(reordered.status.success(), "{}", text(&reordered).1);
    let assert_order = |output: &Output, names: [&str; 3]| {
        let screen = text(output).1;
        let frame = screen.rsplit("\x1b[?2026h").next().unwrap();
        let positions = names.map(|name| frame.find(name).unwrap());
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "{frame}"
        );
        frame.to_owned()
    };
    let frame = assert_order(&reordered, ["Order Amber", "Keep Quartz", "Order Cedar"]);
    assert!(frame.contains("›   Completed   Order Amber"), "{frame}");

    let reopened = terminal_sequence(command(), &["agents"], &[("New task › ", "\x1b")]);
    assert!(reopened.status.success(), "{}", text(&reopened).1);
    assert_order(&reopened, ["Order Amber", "Keep Quartz", "Order Cedar"]);

    let moved_down = terminal_sequence(
        command(),
        &["agents", "--cwd", workspace.0.to_str().unwrap()],
        &[
            ("New task › ", "\x1b[B"),
            ("›   Completed   Order Amber", "\x1b[1;2B"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(moved_down.status.success(), "{}", text(&moved_down).1);
    let screen = text(&moved_down).1;
    let frame = screen.rsplit("\x1b[?2026h").next().unwrap();
    assert!(frame.contains("›   Completed   Order Amber"), "{frame}");
    assert!(!frame.contains("Keep Quartz"), "{frame}");
    assert!(
        frame.find("Order Cedar").unwrap() < frame.find("Order Amber").unwrap(),
        "{frame}"
    );

    let reopened = terminal_sequence(command(), &["agents"], &[("New task › ", "\x1b")]);
    assert!(reopened.status.success(), "{}", text(&reopened).1);
    assert_order(&reopened, ["Order Cedar", "Keep Quartz", "Order Amber"]);

    let pinned = terminal_sequence(
        command(),
        &["agents"],
        &[
            ("New task › ", "\x1b[B"),
            ("›   Completed   Order Cedar", "\x1b[B"),
            ("›   Completed   Keep Quartz", "\x14"),
            ("›*  Completed   Keep Quartz", "\x1b[B\x1b[B"),
            ("›   Completed   Order Cedar", "\x1b[1;2A"),
            ("New task › ", "\x1b"),
        ],
    );
    assert!(pinned.status.success(), "{}", text(&pinned).1);
    let frame = assert_order(&pinned, ["Keep Quartz", "Order Cedar", "Order Amber"]);
    assert!(frame.contains("*  Completed   Keep Quartz"), "{frame}");
    assert!(frame.contains("›   Completed   Order Cedar"), "{frame}");
    assert!(
        frame.find("▾ Pinned").unwrap() < frame.find("Keep Quartz").unwrap()
            && frame.find("Keep Quartz").unwrap() < frame.find("▾ Completed").unwrap(),
        "{frame}"
    );
}

#[test]
fn agents_view_reloads_keybindings_and_prefers_agents_actions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let keybindings = state.path("keybindings.json");
    std::fs::write(
        &keybindings,
        json!({
            "bindings": [{"context":"Agents","bindings":{"ctrl+f":null}}]
        })
        .to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        command
    };
    let unbound = terminal_sequence(
        command(),
        &["agents"],
        &[("New task › ", "\x06"), ("New task › ", "\x03\x03")],
    );
    assert!(unbound.status.success(), "{}", text(&unbound).1);
    assert!(!text(&unbound).1.contains("New task › n:"));

    let commands = ["?", "\x02", "\x03\x03"];
    let mut step = 0;
    let reloaded = drive_terminal(command(), &["agents"], false, move |screen| {
        let end = terminal_prompt(screen, "New task › ")?;
        let input = commands.get(step)?;
        if step == 0 {
            let updated = keybindings.with_extension("tmp");
            std::fs::write(
                &updated,
                json!({
                    "bindings": [
                        {"context":"Agents","bindings":{"ctrl+b":"agents:find"}},
                        {"context":"Chat","bindings":{"ctrl+b":"chat:externalEditor"}}
                    ]
                })
                .to_string(),
            )
            .unwrap();
            std::fs::rename(updated, &keybindings).unwrap();
        }
        step += 1;
        Some((end, (*input).into()))
    });
    assert!(reloaded.status.success(), "{}", text(&reloaded).1);
    let screen = text(&reloaded).1;
    assert!(screen.contains("Ctrl+B find"), "{screen}");
    assert!(!screen.contains("Ctrl+B edit"), "{screen}");
    assert!(screen.contains("New task › n:"), "{screen}");
}

#[test]
fn agents_view_edits_the_dispatch_draft_using_the_chat_keybinding() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("keybindings.json"),
        json!({
            "bindings": [
                {"context":"Chat","bindings":{"ctrl+g":null,"ctrl+e":"chat:externalEditor"}}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .env(
            "VISUAL",
            "sh -c 'test \"$(cat \"$1\")\" = Before && printf After > \"$1\"' editor",
        )
        .current_dir(&workspace.0);
    let result = terminal_sequence(
        command,
        &["agents"],
        &[
            ("New task › ", "Before"),
            ("New task › Before", "\x07"),
            ("New task › Before", "\x05"),
            ("New task › ", "\x03\x03"),
        ],
    );
    assert!(result.status.success(), "{}", text(&result).1);
    assert!(
        text(&result).1.contains("New task › After"),
        "{}",
        text(&result).1
    );
}

#[test]
fn agents_view_repeats_vim_changes_in_the_unsent_dispatch_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("settings.json"),
        r#"{"editorMode":"vim","vimInsertModeRemaps":{"jj":"<Esc>"}}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .env(
            "VISUAL",
            "sh -c 'cp -- \"$1\" captured-draft; printf verified-draft > \"$1\"' editor",
        )
        .current_dir(&workspace.0);
    let output = terminal_sequence(
        command,
        &["agents"],
        &[
            ("Vim INSERT", "one two threejj0dw."),
            ("New task › three", "\x07"),
            ("New task › verified-draft", "\x03\x03"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        std::fs::read_to_string(workspace.path("captured-draft")).unwrap(),
        "three",
    );
}

#[test]
fn agents_view_undoes_the_unsent_dispatch_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence(
        command,
        &["agents", "--trust-project-instructions"],
        &[
            ("New task › ", "dispatch draft"),
            ("New task › dispatch draft", "\x1frewritten"),
            ("New task › rewritten", "\x03\x03"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
}
