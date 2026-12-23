use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::diff_fixtures::worktree_with_diff;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::renderer_fixtures::transcript_row;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;

#[test]
fn theme_hover_background_tracks_a_multiline_prompt_in_both_fullscreen_views() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Previous answer.");
    std::fs::create_dir(state.path("themes")).unwrap();
    std::fs::write(
        state.path("themes/hover.json"),
        r##"{"overrides":{"userMessageBackground":"#123456","userMessageBackgroundHover":"#654321"}}"##,
    )
    .unwrap();
    let mut journal = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    writeln!(
        journal,
        "{}",
        json!({"message":{"role":"user","blocks":[
            {"type":"text","text":"Hover this prompt.\nAlso color this line."}
        ]}})
    )
    .unwrap();
    let before = std::fs::read(&path).unwrap();
    command.env_remove("NO_COLOR");
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
            "--settings",
            r#"{"theme":"custom:hover"}"#,
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => {
                    let end = terminal_prompt(screen, "Enter send")?;
                    let row = transcript_row(&screen[..end], "Hover this prompt.")?;
                    (end, format!("\x1b[<35;10;{row}M"))
                }
                1 => (
                    terminal_prompt(screen, "Enter send")?,
                    "\x1b[<35;1;1M".into(),
                ),
                2 => (terminal_prompt(screen, "Enter send")?, "\x0f".into()),
                3 => {
                    let end = terminal_prompt(screen, "/ search")?;
                    let frame = String::from_utf8_lossy(&screen[..end]);
                    let (_, rows) = frame.rsplit_once("Conversation ·")?;
                    let row = rows
                        .split("\r\n")
                        .position(|line| line.contains("Hover this prompt."))?
                        + 1;
                    (end, format!("\x1b[<35;10;{row}M"))
                }
                4 => (terminal_prompt(screen, "/ search")?, "q".into()),
                5 => (terminal_prompt(screen, "Enter send")?, "/exit\r".into()),
                _ => return None,
            };
            step += 1;
            Some((end, keys))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (chat, transcript) = screen.split_once("Conversation ·").unwrap();
    for view in [chat, transcript] {
        for line in ["Hover this prompt.", "Also color this line."] {
            assert!(
                view.contains(&format!("\x1b[48;2;101;67;33m{line}")),
                "{view}"
            );
        }
    }
    let (_, after_hover) = chat
        .split_once("\x1b[48;2;101;67;33mAlso color this line.")
        .unwrap();
    assert!(
        after_hover.contains("\x1b[48;2;18;52;86mHover this prompt."),
        "{after_hover}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn theme_selection_background_preserves_transcript_mouse_copy() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Copy 界x this");
    std::fs::create_dir(state.path("themes")).unwrap();
    std::fs::write(
        state.path("themes/selection.json"),
        r##"{"overrides":{"selectionBg":"#123456"}}"##,
    )
    .unwrap();
    command.env_remove("NO_COLOR");
    let mut selecting = false;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
            "--settings",
            r#"{"theme":"custom:selection"}"#,
        ],
        true,
        move |screen| {
            if !selecting {
                let end = terminal_prompt(screen, "Enter send")?;
                let row = transcript_row(&screen[..end], "Copy 界x this")?;
                selecting = true;
                return Some((
                    end,
                    format!("\x1b[<0;7;{row}M\x1b[<32;8;{row}M\x1b[<0;8;{row}m"),
                ));
            }
            Some((
                terminal_prompt(screen, "\x1b]52;c;55WMeA==\x07")?,
                "/exit\r".into(),
            ))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("\x1b[48;2;18;52;86m界x\x1b[49m"),
        "{screen}"
    );
}

#[test]
fn theme_diff_backgrounds_distinguish_patch_lines_in_each_renderer() {
    let config = Workspace::new();
    let workspace = Workspace::new();
    worktree_with_diff(&workspace);
    std::fs::write(workspace.path("a tracked.txt"), "++updated diff fixture\n").unwrap();
    std::fs::create_dir(config.path("themes")).unwrap();
    std::fs::write(config.path("settings.json"), r#"{"theme":"custom:patch"}"#).unwrap();
    std::fs::write(
        config.path("themes/patch.json"),
        r##"{"overrides":{"diffAdded":"#123456","diffRemoved":"#654321","composerSidebarBackground":"#192837"}}"##,
    )
    .unwrap();
    for renderer in ["fullscreen", "classic", "no-color"] {
        let mut command = diff_panel_command(&workspace, &config);
        command
            .env(
                "CLAUDE_CODE_NO_FLICKER",
                if renderer == "fullscreen" { "1" } else { "0" },
            )
            .env_remove("NO_COLOR");
        if renderer == "no-color" {
            command.env("NO_COLOR", "1");
        }
        let mut steps = vec![("Enter send", "/diff\r")];
        if renderer == "fullscreen" {
            steps.push(("Session changes", "\x18b"));
            steps.push(("+updated diff fixture", "/exit\r"));
        } else {
            steps.extend([
                ("Enter open", "\r"),
                ("+updated diff fixture", "\x1b"),
                ("Enter open", "\x1b"),
                ("Enter send", "/exit\r"),
            ]);
        }
        let output = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions", "--model", "sonnet"],
            &steps,
            true,
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{renderer}\n{screen}");
        assert_eq!(
            screen.contains("\x1b[48;2;25;40;55mSession changes"),
            renderer == "fullscreen",
            "{screen}"
        );
        assert!(screen.contains("-original diff fixture"), "{screen}");
        assert!(screen.contains("+++updated diff fixture"), "{screen}");
        for (color, line) in [
            ("18;52;86", "+++updated diff fixture"),
            ("101;67;33", "-original diff fixture"),
        ] {
            assert_eq!(
                screen.contains(&format!("\x1b[48;2;{color}m{line}\x1b[0m")),
                renderer != "no-color",
                "{renderer}\n{screen}"
            );
            assert!(
                !screen.contains(&format!("\x1b[48;2;{color}m+++ b/")),
                "{screen}"
            );
        }
    }
}

#[test]
fn theme_mode_accents_follow_the_permission_mode_and_shell_draft() {
    let config = Workspace::new();
    let workspace = Workspace::new();
    std::fs::create_dir(config.path("themes")).unwrap();
    std::fs::write(config.path("settings.json"), r#"{"theme":"custom:modes"}"#).unwrap();
    std::fs::write(
        config.path("themes/modes.json"),
        r##"{"overrides":{"planMode":"#123456","autoAccept":"#654321","bashBorder":"#2468ac"}}"##,
    )
    .unwrap();
    for (mode, rgb) in [("plan", "18;52;86"), ("acceptEdits", "101;67;33")] {
        let mut command = diff_panel_command(&workspace, &config);
        command
            .env("CLAUDE_CODE_NO_FLICKER", "0")
            .env_remove("NO_COLOR");
        let output = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions", "--permission-mode", mode],
            &[
                ("Enter send", "!printf fixture"),
                ("!printf fixture", "\x15"),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{screen}");
        assert!(
            screen.contains(&format!("\x1b[38;2;{rgb}m{mode}\x1b[0m")),
            "{screen}"
        );
        let shell = "\x1b[38;2;36;104;172m── Input";
        let (before, after) = screen.split_once(shell).expect("colored shell border");
        assert!(
            before.contains(&format!("\x1b[38;2;{rgb}m── Input")),
            "{screen}"
        );
        assert!(
            after.contains(&format!("\x1b[38;2;{rgb}m── Input")),
            "{screen}"
        );
    }
}

#[test]
fn theme_editor_creates_and_edits_a_personal_theme() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("TERM", "xterm");
        command
    };
    let created = terminal_sequence(
        command(),
        &["--plain", "--trust-project-instructions"],
        &[
            ("noa-code> ", "/theme\n"),
            ("Choose a plugin menu number", "8\n"),
            ("Theme name: ", "Evening light\n"),
            ("Choose a plugin menu number", "2\n"),
            ("Color for claude", "ansi256(999)\n"),
            ("Color for claude", "rgb(23,45,67)\n"),
            ("Choose a plugin menu number", "17\n"),
            ("Color for diffAdded", "#102030\n"),
            ("Choose a plugin menu number", "28\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    assert!(created.status.success(), "{:?}", text(&created));
    assert!(
        text(&created).1.contains("Enter a valid color"),
        "{:?}",
        text(&created)
    );
    let file = config.join("themes/evening-light.json");
    let mut original = json!({"name":"Evening light","base":"dark","overrides":{
        "claude":"rgb(23,45,67)", "diffAdded":"#102030"
    }});
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap(),
        original
    );
    original["overrides"]["futureToken"] = json!("#030201");
    std::fs::write(&file, original.to_string()).unwrap();

    let edited = terminal_sequence(
        command(),
        &["--plain", "--trust-project-instructions"],
        &[
            ("noa-code> ", "/theme\n"),
            ("Choose a plugin menu number", "10\n"),
            ("Choose a plugin menu number", "1\n"),
            ("Choose a plugin menu number", "2\n"),
            ("Color for claude", "default\n"),
            ("Choose a plugin menu number", "28\n"),
            ("noa-code> ", "/exit\n"),
        ],
    );
    assert!(edited.status.success(), "{:?}", text(&edited));
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&file).unwrap()).unwrap(),
        json!({"name":"Evening light","base":"dark","overrides":{
            "diffAdded":"#102030", "futureToken":"#030201"
        }})
    );
    let selected: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(selected["theme"], "custom:evening-light");
}

#[test]
fn plugin_theme_editor_copies_on_ctrl_e_and_applies_the_saved_palette() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let plugin = workspace.path("plugin");
    let set = |path: &Path, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    set(
        &config.join("settings.json"),
        json!({"theme":"custom:fixture-colors:pine"}),
    );
    set(
        &plugin.join(".claude-plugin/plugin.json"),
        json!({"name":"fixture-colors"}),
    );
    let source = plugin.join("themes/pine.json");
    set(
        &source,
        json!({"name":"Pine fixture","base":"light",
        "overrides":{"claude":"#123456","promptBorder":"#182838","diffAdded":"#012345"}}),
    );
    let original = std::fs::read(&source).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("TERM", "xterm")
        .env_remove("NO_COLOR")
        .arg("--plugin-dir")
        .arg(&plugin);
    let edited = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/theme\r"),
            ("Pine fixture · fixture-colors", "\x05"),
            ("Theme name [Pine fixture]: ", "Pine copy\r"),
            ("Name · Pine copy", "\x1b[B\r"),
            ("Color for claude", "#246\r"),
            ("\x1b[38;2;34;68;102mAccent", "\x1b[A\x1b[A\r"),
            ("Saved custom theme. Theme set to Pine copy.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&edited);
    assert!(edited.status.success(), "{screen}");
    assert_eq!(std::fs::read(&source).unwrap(), original);
    let personal: Value =
        serde_json::from_slice(&std::fs::read(config.join("themes/pine-copy.json")).unwrap())
            .unwrap();
    assert_eq!(
        personal,
        json!({"name":"Pine copy","base":"light",
        "overrides":{"claude":"#246","promptBorder":"#182838","diffAdded":"#012345"}})
    );
    let selected: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(selected["theme"], "custom:pine-copy");
}
