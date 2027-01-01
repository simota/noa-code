use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_PROMPT_FIXTURE;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::collections::VecDeque;

#[test]
fn terminal_help_tabs_browse_builtins_and_available_custom_commands() {
    let workspace = Workspace::new();
    for (name, frontmatter) in [
        (
            "inventory-check",
            "description: Review the local inventory.",
        ),
        (
            "private-helper",
            "description: Hidden helper.\nuser-invocable: false",
        ),
    ] {
        let path = workspace.path(&format!(".claude/skills/{name}"));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\n{frontmatter}\n---\nCheck a fixture."),
        )
        .unwrap();
    }
    let server = workspace.path("help-mcp.sh");
    std::fs::write(&server, MCP_PROMPT_FIXTURE).unwrap();
    let mcp_config = json!({"mcpServers":{"example":{"command":"sh","args":[server]}}}).to_string();
    for fullscreen in [false, true] {
        let state = Workspace::new();
        let (mut command, path) = selection_reply(&state, &workspace, "Previous answer");
        command
            .env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" })
            .env("MCP_CONNECTION_NONBLOCKING", "0");
        let before = std::fs::read(&path).unwrap();
        let mut steps = VecDeque::from([
            ("Enter send", "/help\r"),
            ("[General]  Commands  Custom commands", "\t"),
            ("↓ focus commands", "\x1b[B"),
            ("› /status", "\x1b[B"),
            ("› /doctor", "\x1b[B"),
            ("› /debug", "\x1b[A\x1b[A\x1b[A"),
            ("↓ focus commands", "adv"),
            ("Filter: adv", "\x1b"),
            ("Type to filter commands", "\x1b[C"),
            ("Review the local inventory.", "\x1b[Z"),
            ("Session help · Commands", "\x1b[D"),
            ("Session help · General", "\x1b[Z"),
            ("Session help · Custom commands", "\t"),
            ("Session help · General", "\x1b"),
            ("Enter send", "/exit\r"),
        ]);
        let output = drive_terminal(
            command,
            &[
                "--trust-project-instructions",
                "--resume",
                path.to_str().unwrap(),
                "--mcp-config",
                &mcp_config,
                "--strict-mcp-config",
            ],
            true,
            move |screen| {
                let (marker, keys) = steps.front().copied()?;
                let ready = if steps.len() == 1 {
                    terminal_prompt(screen, "\x1b[?2004h")?
                } else {
                    0
                };
                let end = ready + terminal_prompt(&screen[ready..], marker)?;
                steps.pop_front();
                Some((end, keys.into()))
            },
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{fullscreen}: {screen}");
        assert!(screen.contains("Choose the consultation model"), "{screen}");
        assert!(screen.contains("/inventory-check"), "{screen}");
        assert!(screen.contains("/example:check.docs"), "{screen}");
        assert!(screen.contains("Check documentation"), "{screen}");
        assert!(!screen.contains("/private-helper"), "{screen}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn terminal_help_tabs_honor_tab_and_list_bindings_in_their_own_contexts() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[
            {"context":"Tabs","bindings":{
                "tab":null,"shift+tab":null,"left":null,"right":null,
                "ctrl+x n":"tabs:next","ctrl+b":"tabs:previous"
            }},
            {"context":"Select","bindings":{
                "down":null,"up":null,"ctrl+f":"select:next","ctrl+e":"select:last"
            }},
            {"context":"Help","bindings":{"ctrl+q":"help:dismiss"}}
        ]}"#,
    )
    .unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let mut steps = VecDeque::from([
        ("Trust this workspace", "\x06\r"),
        ("Enter send", "/help\r"),
        (
            "Ctrl+Q closes · Ctrl+B / Ctrl+X N switch tabs",
            "\t\x1b[C\x18n",
        ),
        ("↓ focus commands", "\x06\x1b[B"),
        ("› /status", "\x1b[B\x06"),
        ("› /doctor", "\x06"),
        ("› /debug", "\x05"),
        ("› /workflow-authoring", "\x18n"),
        ("No custom commands available.", "\x02"),
        ("↓ focus commands", "\x11"),
        ("Enter send", "/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let ready = if steps.len() == 1 {
                terminal_prompt(screen, "\x1b[?2004h")?
            } else {
                0
            };
            let end = ready + terminal_prompt(&screen[ready..], marker)?;
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
}

#[test]
fn working_chat_help_tabs_browse_during_the_current_turn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let mut steps = VecDeque::from([
        ("Working · /btw", "/help\r"),
        ("Session help · General", "\x1b[C"),
        ("Session help · Commands", "\t"),
        ("No custom commands available.", "\x1b"),
        ("Working · /btw", "Draft after help"),
        ("› Draft after help", ""),
        ("The worker completed its hook.", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
            "Hold this turn",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "› Draft after help" {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            } else if marker == "The worker completed its hook." {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Queued: /help"), "{screen}");
}

#[test]
fn terminal_prompt_shortcuts_toggle_and_use_help_bindings_in_both_renderers() {
    for fullscreen in [false, true] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        std::fs::write(
            state.path("keybindings.json"),
            r#"{"bindings":[{"context":"Help","bindings":{
                "escape":null,"ctrl+x y":"help:dismiss","z":"help:dismiss"
            }}]}"#,
        )
        .unwrap();
        let (mut command, path) = selection_reply(&state, &workspace, "Previous answer");
        command.env("CLAUDE_CODE_NO_FLICKER", if fullscreen { "1" } else { "0" });
        let before = std::fs::read(&path).unwrap();
        let title = "Prompt shortcuts · ? or Ctrl+X Y closes";
        let mut steps = VecDeque::from([
            ("Enter send", "?"),
            (title, "\x0c"),
            (title, "z"),
            ("Enter send", "z draft?"),
            ("› z draft?", "\x03?"),
            (title, "\x18y"),
            ("Enter send", "/help keys\r"),
            ("↑↓ scroll · PgUp/PgDn page · Ctrl+X Y closes", "\x18y"),
            ("Enter send", "/exit\r"),
        ]);
        let output = drive_terminal(
            command,
            &[
                "--trust-project-instructions",
                "--resume",
                path.to_str().unwrap(),
            ],
            true,
            move |screen| {
                let (marker, keys) = steps.front().copied()?;
                let raw = if steps.len() == 1 {
                    terminal_prompt(screen, "\x1b[?2004h")?
                } else {
                    0
                };
                let end = raw + terminal_prompt(&screen[raw..], marker)?;
                steps.pop_front();
                Some((end, keys.into()))
            },
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{fullscreen}: {screen}");
        assert!(screen.contains("Editing keys"), "{screen}");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[test]
fn terminal_prompt_shortcuts_in_vim_normal_preserve_the_draft_and_mode() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(state.path("settings.json"), r#"{"editorMode":"vim"}"#).unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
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
                0 => (terminal_prompt(screen, "Vim INSERT")?, "draft?\x1b"),
                1 => (terminal_prompt(screen, "Vim NORMAL")?, "v?"),
                2 => (terminal_prompt(screen, "Vim VISUAL")?, "\x1b"),
                3 => (terminal_prompt(screen, "Vim NORMAL")?, "?"),
                4 => (
                    terminal_prompt(screen, "Prompt shortcuts · ? or Esc closes")?,
                    "\x1b",
                ),
                5 => {
                    let mode = terminal_prompt(screen, "Vim NORMAL")?;
                    let draft = mode + terminal_prompt(&screen[mode..], "› draft?")?;
                    let end = draft + terminal_prompt(&screen[draft..], "Enter send")?;
                    (end, "\x03i/exit\r")
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
}

#[test]
fn working_chat_prompt_shortcuts_close_without_interrupting_the_turn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Help","bindings":{"ctrl+q":"help:dismiss"}}]}"#,
    )
    .unwrap();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let title = "Prompt shortcuts · ? or Ctrl+Q closes";
    let mut steps = VecDeque::from([
        ("Working · /btw", "?"),
        (title, "\x11"),
        ("Working · /btw", "?"),
        (title, "\x1b"),
        ("Working · /btw", "?"),
        (title, "Next draft?"),
        ("› Next draft?", ""),
        ("The worker completed its hook.", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
            "Hold this turn",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "› Next draft?" {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            } else if marker == "The worker completed its hook." {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Enter queue"), "{screen}");
    assert!(!screen.contains("Queued: Next draft?"), "{screen}");
}

#[test]
fn terminal_help_prints_the_topic_in_screen_reader_mode() {
    for extra in [&[][..], &["--auto-route"][..]] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .env("TERM", "xterm")
            .current_dir(&workspace.0);
        let mut args = vec!["--trust-project-instructions", "--ax-screen-reader"];
        args.extend_from_slice(extra);
        let mut requested = false;
        let output = drive_terminal(command, &args, true, move |screen| {
            if !requested {
                let end = terminal_prompt(screen, "you: ")?;
                requested = true;
                return Some((end, "/help add-dir\r".into()));
            }
            let details = terminal_prompt(screen, "/add-dir <path>")?;
            let prompt = terminal_prompt(&screen[details..], "you: ")?;
            Some((details + prompt, "/exit\r".into()))
        });
        let screen = text(&output).1;
        assert!(output.status.success(), "{screen}");
        assert!(!screen.contains("\x1b[?1049h"), "{screen}");
        assert!(!screen.contains("Model request failed"), "{screen}");
    }
}

#[test]
fn working_terminal_help_keeps_the_turn_and_queued_input_running() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let release = workspace.path("release");
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        (
            "Enter send",
            "!printf 'waiting-%s\\n' for-help; while [ ! -f release ]; do sleep .02; done; printf 'released-%s\\n' during-help\r",
        ),
        (
            "waiting-for-help",
            "!printf '%s' done > queued-result; printf 'next-%s\\n' dispatched\r",
        ),
        ("Queued: !printf", "/help keys\r"),
        ("Esc closes", ""),
        ("released-during-help", "\x1b"),
        ("next-dispatched", "/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            let end = if marker == "next-dispatched" {
                end + terminal_prompt(&screen[end..], "Enter send")?
            } else {
                end
            };
            steps.pop_front();
            if marker == "Esc closes" {
                std::fs::write(&release, "").unwrap();
            }
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.find("Editing keys").unwrap() < screen.find("released-during-help").unwrap());
    assert!(!screen.contains("Queued: /help"), "{screen}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("queued-result")).unwrap(),
        "done"
    );
}
