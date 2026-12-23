use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[test]
fn agents_view_autocomplete_keybindings_apply_to_dispatch_input() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    workspace.git(&["init", "-q", "dispatch-one"]);
    workspace.git(&["init", "-q", "dispatch-two"]);
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Autocomplete","bindings":{
            "tab":null, "escape":null,
            "ctrl+x ctrl+y":"autocomplete:accept",
            "ctrl+s":"autocomplete:next",
            "ctrl+q":"autocomplete:dismiss"
        }}]})
        .to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence(
        command,
        &["agents"],
        &[
            ("New task › ", "@dis"),
            ("Ctrl+X Ctrl+Y complete · Ctrl+Q dismiss", "\t\x13\x11"),
            ("Enter open/start", "\t\x7fs"),
            ("› @dispatch-one  ·  Directory", "\x13\x18\x19"),
            ("New task › @dispatch-two ", "\x15/exit\r"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("New task › @dispatch-one "), "{screen}");
}

#[test]
fn agents_view_prompt_shortcuts_use_the_help_context() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Help","bindings":{"ctrl+q":"help:dismiss"}}]}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence(
        command,
        &["agents"],
        &[
            ("New task › ", "?"),
            ("? or Ctrl+Q closes", "\x11"),
            ("? shortcuts", "?"),
            ("? or Ctrl+Q closes", "Agent draft?"),
            ("New task › Agent draft?", "\x15/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
}

#[test]
fn agents_view_keeps_vim_normal_completion_until_the_draft_changes() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    workspace.git(&["init", "-q", "dispatch-one"]);
    workspace.git(&["init", "-q", "dispatch-two"]);
    std::fs::write(state.path("settings.json"), r#"{"editorMode":"vim"}"#).unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Autocomplete","bindings":{"escape":null,"tab":null,"x":"autocomplete:accept"}}]}"#,
    ).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut stage = 0;
    let output = drive_terminal(command, &["agents"], false, move |screen| {
        let (end, keys) = match stage {
            0 => (terminal_prompt(screen, "Vim INSERT")?, "@dis"),
            1 => {
                let draft = terminal_prompt(screen, "New task › @dis")?;
                (
                    draft + terminal_prompt(&screen[draft..], "X complete")?,
                    "\x1b",
                )
            }
            2 => {
                let mode = terminal_prompt(screen, "Vim NORMAL")?;
                (
                    mode + terminal_prompt(&screen[mode..], "X complete")?,
                    "h\x1b[Bx",
                )
            }
            3 => (
                terminal_prompt(screen, "New task › @dispatch-two ")?,
                "\x03\x04\x04",
            ),
            _ => return None,
        };
        stage += 1;
        Some((end, keys.into()))
    });
    assert!(output.status.success(), "{}", text(&output).1);
}

#[test]
fn agents_view_completes_slash_commands_and_dispatches_the_selected_skill() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let skills = workspace.path(".claude/skills");
    let commands = workspace.path(".claude/commands");
    std::fs::create_dir_all(skills.join("dispatch-audit")).unwrap();
    std::fs::create_dir_all(skills.join("hidden-audit")).unwrap();
    std::fs::create_dir_all(&commands).unwrap();
    std::fs::write(
        skills.join("dispatch-audit/SKILL.md"),
        "---\nname: dispatch-audit\ndescription: Inspect fixtures.\n---\nReview $ARGUMENTS.",
    )
    .unwrap();
    std::fs::write(
        skills.join("hidden-audit/SKILL.md"),
        "---\nname: hidden-audit\nuser-invocable: false\n---\nHidden.",
    )
    .unwrap();
    std::fs::write(
        commands.join("dispatch-legacy.md"),
        "Review legacy fixtures.",
    )
    .unwrap();
    let plugin = workspace.path("plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("skills/check")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"samples"}"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("skills/check/SKILL.md"),
        "---\nname: check\ndescription: Check a fixture.\n---\nCheck the fixture.",
    )
    .unwrap();
    let settings = json!({"hooks":{
        "UserPromptExpansion":[{"matcher":"^dispatch-audit$","hooks":[{
            "type":"command","command":"cat > expanded.json; printf 'Dispatch fixture blocked' >&2; exit 2",
        }]}],
    }}).to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence(
        command(),
        &[
            "agents",
            "--trust-project-instructions",
            "--settings",
            &settings,
            "--plugin-dir",
            plugin.to_str().unwrap(),
        ],
        &[
            ("New task › ", "/colo"),
            ("› /color  ·  Command", "\t"),
            ("New task › /color ", "\x15/dispatch-l"),
            ("› /dispatch-legacy  ·  Skill", "\t"),
            ("New task › /dispatch-legacy ", "\x15/samples:ch"),
            ("› /samples:check  ·  Skill", "\t"),
            ("New task › /samples:check ", "\x15/hidden-audit"),
            ("New task › /hidden-audit", "\t"),
            ("Enter open/start", "\x15/status\r"),
            ("/status isn't available in agent view.", ""),
            ("New task › /status", "\x15/dispatch-a"),
            ("› /dispatch-audit  ·  Skill", "\t"),
            ("New task › /dispatch-audit ", "alpha beta\r"),
            ("/dispatch-audit alpha beta  ·  ", "/exit\r"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("/hidden-audit  ·  Skill"), "{screen}");
    let output = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let id = rows[0]["sessionId"].as_str().unwrap();
    let expanded = workspace.path("expanded.json");
    let deadline = Instant::now() + Duration::from_secs(5);
    let expansion = loop {
        if let Ok(bytes) = std::fs::read(&expanded)
            && let Ok(event) = serde_json::from_slice::<Value>(&bytes)
        {
            break event;
        }
        assert!(
            Instant::now() < deadline,
            "skill expansion hook was not reached"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert_eq!(expansion["expansion_type"], "slash_command");
    assert_eq!(expansion["command_args"], "alpha beta");
}

#[test]
fn agents_view_dispatches_init_as_a_builtin_prompt_and_preserves_the_invocation() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let invocation = "/init Focus on integration tests";
    let settings = json!({"hooks":{
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat > submitted.json"}]}],
        "UserPromptExpansion":[{"matcher":"^init$","hooks":[{
            "type":"command","command":"cat > expanded.json",
        }]}],
    }})
    .to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence(
        command(),
        &[
            "agents",
            "--trust-project-instructions",
            "--settings",
            &settings,
        ],
        &[
            ("New task › ", "/ini"),
            ("› /init  ·  Command", "\t"),
            ("New task › /init ", "Focus on integration tests\r"),
            ("/init Focus on integration tests  ·  ", "/exit\r"),
        ],
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let output = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["name"], invocation);
    let id = rows[0]["sessionId"].as_str().unwrap();
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let saved = loop {
        if let Ok(saved) = noa_code_agent::Session::read(&transcript)
            && saved
                .messages
                .iter()
                .any(noa_code_core::Message::has_user_input)
        {
            break saved;
        }
        assert!(
            Instant::now() < deadline,
            "initial model prompt was not recorded"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let read_hook = |name| -> Value {
        serde_json::from_slice(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
    };
    assert_eq!(read_hook("submitted.json")["prompt"], invocation);
    let expansion = read_hook("expanded.json");
    assert_eq!(expansion["command_source"], "builtin");
    assert_eq!(expansion["command_name"], "init");
    assert_eq!(expansion["command_args"], "Focus on integration tests");
    assert_eq!(
        saved.task_inputs.iter().flatten().next().unwrap().text,
        invocation
    );
    let prompt = saved
        .messages
        .iter()
        .find(|message| message.has_user_input())
        .unwrap();
    let prompt = noa_code_agent::response_text(&prompt.blocks);
    assert!(
        prompt.contains("<selected_skill name=\"init\">"),
        "{prompt}"
    );
    assert!(prompt.contains(".claude/CLAUDE.md"), "{prompt}");
    assert!(
        prompt.contains("preserve the file and report suggested improvements"),
        "{prompt}"
    );
}

#[test]
fn agents_view_dispatches_init_with_guided_setup_from_environment_or_settings() {
    for (environment, settings, guided) in [
        ("on", json!({}), true),
        ("0", json!({"env":{"CLAUDE_CODE_NEW_INIT":"1"}}), true),
        ("1", json!({"env":{"CLAUDE_CODE_NEW_INIT":"0"}}), false),
    ] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let command = || {
            let mut command = offline_command(&state, &workspace);
            command
                .env("CLAUDE_CONFIG_DIR", &state.0)
                .env("CLAUDE_CODE_NEW_INIT", environment)
                .env("TERM", "xterm");
            command
        };
        let output = terminal_sequence(
            command(),
            &[
                "agents",
                "--trust-project-instructions",
                "--settings",
                &settings.to_string(),
            ],
            &[("New task › ", "/init\r"), ("/init  ·  ", "/exit\r")],
        );
        assert!(output.status.success(), "{}", text(&output).1);
        let output = command()
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let rows: Vec<Value> = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        let id = rows[0]["sessionId"].as_str().unwrap();
        let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
        let deadline = Instant::now() + Duration::from_secs(5);
        let prompt = loop {
            if let Ok(saved) = noa_code_agent::Session::read(&transcript)
                && let Some(message) = saved
                    .messages
                    .iter()
                    .find(|message| message.has_user_input())
            {
                break noa_code_agent::response_text(&message.blocks);
            }
            assert!(
                Instant::now() < deadline,
                "initial model prompt was not recorded"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(stopped.status.success(), "{}", text(&stopped).1);
        assert!(
            prompt.contains("\n/init\n\n<selected_skill name=\"init\">"),
            "{prompt}"
        );
        for step in [
            "AskUserQuestion",
            "CLAUDE.local.md",
            ".claude/skills/",
            ".claude/settings.json",
            "read-only exploration",
            "explicit approval",
        ] {
            assert_eq!(
                prompt.contains(step),
                guided,
                "{environment} {settings}: {step}\n{prompt}"
            );
        }
    }
}
