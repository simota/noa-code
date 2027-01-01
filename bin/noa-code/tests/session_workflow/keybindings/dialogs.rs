use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::drive_terminal_with_input;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn terminal_confirmation_keybindings_toggle_cancel_and_confirm_fast_mode() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::create_dir(state.path("themes")).unwrap();
    std::fs::write(state.path("settings.json"), r#"{"theme":"custom:speed"}"#).unwrap();
    std::fs::write(
        state.path("themes/speed.json"),
        r##"{"overrides":{"fastMode":"#2468ac"}}"##,
    )
    .unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[
            {"context":"Confirmation","bindings":{
                "enter":null, "escape":null, "tab":null, "space":null,
                "ctrl+t":"confirm:nextField",
                "ctrl+x y":"confirm:yes",
                "ctrl+q":"confirm:no"
            }},
            {"context":"Settings","bindings":{"escape":null,"ctrl+w":"confirm:no"}}
        ]})
        .to_string(),
    )
    .unwrap();
    let mut command = diff_panel_command(&workspace, &state);
    command
        .env("CLAUDE_CODE_NO_FLICKER", "0")
        .env_remove("NO_COLOR");
    let fast_hint = "Ctrl+T toggle · Ctrl+X Y confirm · Ctrl+Q cancel";
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "Enter send")?, "/config\r"),
                1 => (
                    terminal_prompt(screen, "Settings · Enter selects · Ctrl+W closes")?,
                    "\x17",
                ),
                2 => (terminal_prompt(screen, "Enter send")?, "/fast\r"),
                3 => (terminal_prompt(screen, fast_hint)?, "\x14"),
                4 => (terminal_prompt(screen, "Fast mode ON")?, "\x11"),
                5 => {
                    let cancelled = terminal_prompt(screen, "Fast mode unchanged.")?;
                    (
                        cancelled + terminal_prompt(&screen[cancelled..], "Enter send")?,
                        "/fast\r",
                    )
                }
                6 => (terminal_prompt(screen, fast_hint)?, "\x14"),
                7 => (terminal_prompt(screen, "Fast mode ON")?, "\x18y"),
                8 => {
                    let saved = terminal_prompt(screen, "Fast mode ON · Switched to")?;
                    (
                        saved + terminal_prompt(&screen[saved..], "Enter send")?,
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
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("\x1b[38;2;36;104;172mFast mode ON\x1b[0m"),
        "{screen}"
    );
    assert!(screen.contains("\x1b[38;2;36;104;172m↯\x1b[0m"), "{screen}");
    let settings: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["fastMode"], true);
}

#[test]
fn terminal_confirmation_keybindings_change_thinking_while_idle_and_working() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("settings.json"),
        json!({
            "alwaysThinkingEnabled":true,
            "hooks":{"UserPromptSubmit":[{"hooks":[
                {"type":"command","command":"sh ./hook.sh","timeout":5}
            ]}]}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Confirmation","bindings":{
            "enter":null,"down":null,
            "ctrl+n":"confirm:next","ctrl+y":"confirm:yes"
        }}]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path("hook.sh"),
        r#"cat >/dev/null
while [ ! -f release ]; do sleep 0.02; done
printf '%s\n' '{"decision":"block","reason":"Thinking fixture released"}'
"#,
    )
    .unwrap();
    let release = workspace.path("release");
    let mut stage = 0;
    let output = drive_terminal(
        diff_panel_command(&workspace, &state),
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-4-6",
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "Enter send")?, "\x1bt"),
                1 => (terminal_prompt(screen, "> 1. On")?, "\x0e\x19"),
                2 => {
                    let changed = terminal_prompt(screen, "Thinking off")?;
                    (
                        changed + terminal_prompt(&screen[changed..], "Enter send")?,
                        "Start held turn\r",
                    )
                }
                3 => {
                    let left = terminal_prompt(screen, "\x1b[?2004l")?;
                    (
                        left + terminal_prompt(&screen[left..], "\x1b[?2004h")?,
                        "\x1bt",
                    )
                }
                4 => (terminal_prompt(screen, "On  [Off]")?, "\x0e\x19"),
                5 => {
                    let changed = terminal_prompt(screen, "Thinking on")?;
                    std::fs::write(&release, "").unwrap();
                    (changed, "")
                }
                6 => {
                    let released = terminal_prompt(screen, "Thinking fixture released")?;
                    (
                        released + terminal_prompt(&screen[released..], "Enter send")?,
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
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Thinking on"), "{screen}");
    assert!(screen.contains("Thinking off"), "{screen}");
}

#[test]
fn terminal_select_keybindings_navigate_settings_and_cancel_the_model_picker() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("settings.json"),
        r#"{"preferredNotifChannel":"terminal_bell"}"#,
    )
    .unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[
            {"context":"Select","bindings":{
                "ctrl+x n":"select:next",
                "enter":null,
                "ctrl+y":"select:accept",
                "escape":null,
                "ctrl+q":"select:cancel"
            }},
            {"context":"Settings","bindings":{"enter":null,"ctrl+y":"select:accept"}}
        ]})
        .to_string(),
    )
    .unwrap();
    let mut command = diff_panel_command(&workspace, &state);
    command.env("CLAUDE_CODE_NO_FLICKER", "0");
    let mut steps = [
        ("Trust this workspace", "\x1b[B\x19"),
        ("Enter send", "/config\r"),
        ("Settings ·", "\x1b[A\x19"),
        ("> Terminal bell", "\x18n\x19"),
        ("Enter send", "/model\r"),
        ("Ctrl+Y save · s this session · Ctrl+Q cancel", "\x11"),
        ("Enter send", "/exit\r"),
    ]
    .into_iter()
    .peekable();
    let output = drive_terminal_with_input(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        true,
        move |screen| {
            let (prompt, keys) = *steps.peek()?;
            let end = terminal_prompt(screen, prompt)?;
            steps.next();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Set Local notifications to iTerm2"),
        "{screen}"
    );
    let settings: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["preferredNotifChannel"], "iterm2");
    assert!(settings.get("model").is_none());
}

#[test]
fn terminal_config_changes_the_vim_editor_in_the_same_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Saved answer");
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
                0 => (terminal_prompt(screen, "Enter send")?, "/config\r"),
                1 => (terminal_prompt(screen, "Settings ·")?, "\x1b[A\x1b[A\r"),
                2 => (terminal_prompt(screen, "> Normal")?, "\x1b[B\r"),
                3 => {
                    let saved = terminal_prompt(screen, "Set Editor mode to Vim")?;
                    (
                        saved + terminal_prompt(&screen[saved..], "Vim INSERT")?,
                        "/config editorMode=normal\r",
                    )
                }
                4 => {
                    let saved = terminal_prompt(screen, "Set Editor mode to Normal")?;
                    (
                        saved + terminal_prompt(&screen[saved..], "Enter send")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let config: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(config["editorMode"], "normal");
}

#[test]
fn a_menu_keeps_a_keybindings_error_on_the_screen_while_it_redraws() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let bindings = state.path("keybindings.json");
    std::fs::write(&bindings, "{}").unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut step = 0;
    let output = drive_terminal_with_input(
        command,
        &["--trust-project-instructions"],
        true,
        move |screen| {
            let reply = match step {
                0 => (terminal_prompt(screen, "Trust this workspace")?, "\x1b[B\r"),
                1 => (terminal_prompt(screen, "Enter send")?, "/config\r"),
                2 => {
                    let end = terminal_prompt(screen, "Settings")?;
                    std::fs::write(&bindings, "{ not json").unwrap();
                    (end, "\x1b[B")
                }
                3 | 4 => (
                    terminal_prompt(screen, "Cannot load keybindings.json")?,
                    "\x1b[B",
                ),
                5 => (
                    terminal_prompt(screen, "Cannot load keybindings.json")?,
                    "\x1b",
                ),
                6 => (terminal_prompt(screen, "IDLE")?, "/exit\r"),
                _ => return None,
            };
            step += 1;
            Some((reply.0, reply.1.into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
}
