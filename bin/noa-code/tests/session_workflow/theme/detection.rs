use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::Path;

#[test]
fn plugin_theme_picker_previews_and_persists_a_manifest_theme() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let plugin = workspace.path("plugin");
    let set = |path: &Path, value: Value| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, value.to_string()).unwrap();
    };
    let user = config.join("settings.json");
    set(&user, json!({"verbose":false}));
    set(
        &config.join("themes/personal.json"),
        json!({"name":"Personal theme"}),
    );
    set(
        &plugin.join(".claude-plugin/plugin.json"),
        json!({"name":"fixture-colors","experimental":{"themes":["./colors/pine.json","./missing.json"]}}),
    );
    set(
        &plugin.join("themes/ignored.json"),
        json!({"name":"Ignored default theme"}),
    );
    set(
        &plugin.join("colors/pine.json"),
        json!({"name":"Pine fixture","base":"dark","overrides":{
            "claude":"#123456","promptBorder":"rgb(44, 66, 88)","diffAdded":"#234567"
        }}),
    );
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("TERM", "xterm")
            .env_remove("NO_COLOR")
            .env("NOA_TEST_TERMINAL_ROWS", "28")
            .arg("--plugin-dir")
            .arg(&plugin);
        command
    };
    let selected = run_on_terminal(
        command(),
        &["--plain", "--trust-project-instructions"],
        "/theme\n9\n/exit\n",
    );
    let (stdout, stderr) = text(&selected);
    assert!(selected.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("8. Personal theme"), "{stdout}");
    assert!(
        stdout.contains("9. Pine fixture · fixture-colors"),
        "{stdout}"
    );
    assert!(!stdout.contains("Ignored default theme"), "{stdout}");
    assert!(stdout.contains("Theme set to Pine fixture."), "{stdout}");
    assert!(
        stderr.contains("themes path \"./missing.json\""),
        "{stderr}"
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&user).unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"verbose":false,"theme":"custom:fixture-colors:pine"})
    );

    let preview = terminal_sequence_with_stdout(
        command(),
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/theme\r"),
            ("\x1b[38;2;18;52;86mAccent", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&preview);
    assert!(preview.status.success(), "{screen}");
    assert!(screen.contains("\x1b[38;2;18;52;86mAccent"), "{screen}");
    assert!(
        screen.contains("\x1b[48;2;35;69;103mAdded\x1b[0m"),
        "{screen}"
    );
    assert!(screen.contains("\x1b[38;2;44;66;88m── Input"), "{screen}");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&user).unwrap()).unwrap(),
        saved
    );
}

#[test]
fn theme_auto_tracks_terminal_background_without_consuming_draft_input() {
    let config = Workspace::new();
    let workspace = Workspace::new();
    let preference = config.path("settings.json");
    std::fs::write(&preference, r#"{"theme":"auto"}"#).unwrap();
    let mut command = diff_panel_command(&workspace, &config);
    command.env("COLORFGBG", "15;0").env_remove("NO_COLOR");
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &["--trust-project-instructions"],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (
                    terminal_prompt(screen, "\x1b]11;?\x1b\\")?,
                    "\x1b]11;rgb:eeee/eeee/eeee\x1b\\",
                ),
                1 => (terminal_prompt(screen, "\x1b[38;5;4m› ")?, "keep this "),
                2 => (
                    terminal_prompt(screen, "\x1b]11;?\x1b\\")?,
                    "\x1b]11;rgb:10/10/10\x07draft",
                ),
                3 => {
                    let marker = terminal_prompt(screen, "\x1b[38;5;12m› ")?;
                    let draft = terminal_prompt(&screen[marker..], "keep this draft")?;
                    (marker + draft, "\x15/exit\r")
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("\x1b[38;5;4m› "), "{screen}");
    assert!(
        screen.contains("\x1b[38;5;12m› \x1b[0mkeep this draft"),
        "{screen}"
    );
    assert!(!screen.contains("11;rgb:"), "{screen}");
    assert_eq!(
        std::fs::read_to_string(preference).unwrap(),
        r#"{"theme":"auto"}"#
    );
}

#[test]
fn theme_auto_keeps_the_environment_fallback_when_the_terminal_does_not_reply() {
    let config = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(config.path("settings.json"), r#"{"theme":"auto"}"#).unwrap();
    let mut command = diff_panel_command(&workspace, &config);
    command.env("COLORFGBG", "0;15").env_remove("NO_COLOR");
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/theme dark\r"),
            ("Theme set to Dark.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("\x1b[38;5;4m› "), "{screen}");
    assert!(screen.contains("\x1b[38;5;12m› "), "{screen}");
    assert_eq!(screen.matches("\x1b]11;?\x1b\\").count(), 1, "{screen}");
}

#[test]
fn personal_theme_file_updates_redraw_an_idle_prompt_without_losing_its_draft() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let themes = config.join("themes");
    std::fs::create_dir_all(&themes).unwrap();
    let settings = config.join("settings.json");
    let preference = br#"{"theme":"custom:live"}"#;
    std::fs::write(&settings, preference).unwrap();
    let path = themes.join("live.json");
    let document = |color| json!({"overrides":{"promptBorder":color}}).to_string();
    std::fs::write(&path, document("#123456")).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", workspace.path("state"))
        .env("TERM", "xterm")
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env_remove("NO_COLOR");
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &["--trust-project-instructions"],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "Enter send")?, "keep this draft"),
                1 => {
                    let end = terminal_prompt(screen, "keep this draft")?;
                    let staged = path.with_extension("tmp");
                    std::fs::write(&staged, document("#365478")).unwrap();
                    std::fs::rename(staged, &path).unwrap();
                    (end, "")
                }
                2 => {
                    let border = terminal_prompt(screen, "\x1b[38;2;54;84;120m── Input")?;
                    let end = border + terminal_prompt(&screen[border..], "keep this draft")?;
                    std::fs::remove_file(&path).unwrap();
                    (end, "")
                }
                3 => {
                    let border = terminal_prompt(screen, "\x1b[38;5;6m── Input")?;
                    let end = border + terminal_prompt(&screen[border..], "keep this draft")?;
                    std::fs::write(&path, document("#789abc")).unwrap();
                    (end, "")
                }
                4 => {
                    let border = terminal_prompt(screen, "\x1b[38;2;120;154;188m── Input")?;
                    let end = border + terminal_prompt(&screen[border..], "keep this draft")?;
                    (end, "\x15/exit\r")
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    for color in ["18;52;86", "54;84;120", "120;154;188"] {
        assert!(
            screen.contains(&format!("\x1b[38;2;{color}m── Input")),
            "{screen}"
        );
    }
    assert_eq!(std::fs::read(settings).unwrap(), preference);
}
