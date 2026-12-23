use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::mcp_fixtures::MCP_PROMPT_FIXTURE;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn chat_submit_and_newline_bindings_swap_enter_in_terminal_prompts() {
    for (mode, prompt) in [
        (None, "Shift+Enter send"),
        (Some("--plain"), "noa-code> "),
        (Some("--ax-screen-reader"), "you: "),
    ] {
        let state = Workspace::new();
        let work = Workspace::new();
        std::fs::write(
            state.path("keybindings.json"),
            r#"{"bindings":[{"context":"Chat","bindings":{"enter":"chat:newline","shift+enter":"chat:submit"}}]}"#,
        )
        .unwrap();
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("TERM", "xterm")
            .env_remove("TERM_PROGRAM")
            .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("CLAUDE_AX_STARTUP_QUIET_MS", "0")
            .current_dir(&work.0);
        let args = ["--trust-project-instructions"]
            .into_iter()
            .chain(mode)
            .collect::<Vec<_>>();
        let output = terminal_sequence_with_stdout(
            command,
            &args,
            &[
                (
                    prompt,
                    "/config\rpreferredNotifChannel=terminal_bell\x1b[13;2u",
                ),
                ("Set Local notifications to Terminal bell", ""),
                (prompt, "/exit\x1b[13;2u"),
            ],
            true,
        );
        assert!(output.status.success(), "{mode:?}: {}", text(&output).1);
        let saved: Value =
            serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
        assert_eq!(saved["preferredNotifChannel"], "terminal_bell", "{mode:?}");
    }
}

#[test]
fn chat_command_keybinding_runs_a_slash_command_and_keeps_the_draft() {
    let state = Workspace::new();
    let work = Workspace::new();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{"meta+g":"command:cost","meta+u":"command:noa-fixture-missing"}}]}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .env("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1")
        .env(
            "VISUAL",
            "sh -c 'cp -- \"$1\" captured-draft; printf verified-draft > \"$1\"' editor",
        )
        .current_dir(&work.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "draft stays"),
            ("draft stays", "\x1bu\x1bg"),
            ("Estimated cost:", ""),
            ("Enter send", "\x07"),
            ("verified-draft", "\x03\x03"),
        ],
        true,
    );
    let (_, terminal) = text(&output);
    assert!(output.status.success(), "{terminal}");
    assert_eq!(
        std::fs::read(work.path("captured-draft")).unwrap(),
        b"draft stays"
    );
    assert!(!terminal.contains("Model request failed"), "{terminal}");
}

#[test]
fn attached_command_keybinding_uses_the_workers_commands_and_keeps_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "46252716-c81d-47f7-84a3-4555aa5e05e1";
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{"meta+g":"command:cost","meta+u":"command:noa-fixture-missing","meta+d":"command:detach"}}]}"#,
    )
    .unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .env(
                "VISUAL",
                "sh -c 'cp -- \"$1\" captured-draft; printf verified-draft > \"$1\"' editor",
            );
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "/autocompact",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let attached = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "draft stays"),
            ("draft stays", "\x1bu\x1bg"),
            ("Estimated cost:", "\x07"),
            ("verified-draft", "\x1bd"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&attached).1;
    assert!(attached.status.success(), "{screen}");
    assert_eq!(
        std::fs::read(workspace.path("captured-draft")).unwrap(),
        b"draft stays"
    );
    assert!(!screen.contains("Model request failed"), "{screen}");
}

#[test]
fn attached_command_keybinding_resolves_worker_skills_and_mcp_prompts() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "55bed3d1-ebaa-465d-af38-a3aec31a4a21";
    for (name, content) in [
        ("local-skill", "---\nname: local-skill\n---\nVisible skill."),
        (
            "hidden-skill",
            "---\nuser-invocable: false\n---\nHidden skill.",
        ),
    ] {
        let directory = workspace.path(&format!(".claude/skills/{name}"));
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("SKILL.md"), content).unwrap();
    }
    let server = workspace.path("mcp.sh");
    std::fs::write(&server, MCP_PROMPT_FIXTURE).unwrap();
    let mcp_config = json!({"mcpServers":{"example":{"command":"sh","args":[server]}}}).to_string();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{"meta+s":"command:local-skill","meta+h":"command:hidden-skill","meta+m":"command:mcp__example__check.docs"}}]}"#,
    )
    .unwrap();
    let settings = json!({"hooks":{
        "UserPromptSubmit":[{"hooks":[{"type":"command","command":"cat >> submitted; printf '\\n' >> submitted"}]}],
        "UserPromptExpansion":[
            {"matcher":"^local-skill$","hooks":[{"type":"command","command":"cat > skill-expansion; printf 'Bound skill blocked' >&2; exit 2"}]},
            {"matcher":"^example:check\\.docs$","hooks":[{"type":"command","command":"cat > mcp-expansion; printf 'Bound MCP prompt blocked' >&2; exit 2"}]},
        ]
    }})
    .to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--settings",
            &settings,
            "--strict-mcp-config",
            "--mcp-config",
            &mcp_config,
            "--",
            "/autocompact",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let attached = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "\x1bh\x1bs"),
            ("Bound skill blocked", "\x1bm"),
            ("Bound MCP prompt blocked", "\x1a"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(attached.status.success(), "{}", text(&attached).1);
    let read = |name| {
        serde_json::from_slice::<Value>(&std::fs::read(workspace.path(name)).unwrap()).unwrap()
    };
    assert_eq!(read("skill-expansion")["expansion_type"], "slash_command");
    assert_eq!(read("mcp-expansion")["expansion_type"], "mcp_prompt");
    let submitted = std::fs::read_to_string(workspace.path("submitted")).unwrap();
    assert!(!submitted.contains("hidden-skill"), "{submitted}");
}

#[test]
fn attached_command_keybinding_cannot_become_a_prompt_when_slash_commands_are_disabled() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "60cc0866-88a0-4824-855f-898f976af991";
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{"meta+g":"command:cost","meta+u":"command:noa-fixture-missing"}}]}"#,
    )
    .unwrap();
    std::fs::write(
        workspace.path("prompt-hook.sh"),
        r#"cat >> prompts
printf '\n' >> prompts
printf '%s\n' '{"decision":"block","reason":"Fixture blocked the prompt."}'
"#,
    )
    .unwrap();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./prompt-hook.sh"
    }]}]}})
    .to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--disable-slash-commands",
            "--session-id",
            id,
            "--settings",
            &settings,
            "first prompt",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let mut steps = VecDeque::from([
        ("Fixture blocked the prompt.", "\x1bg\x1butyped prompt\r"),
        ("Fixture blocked the prompt.", "\x1a"),
    ]);
    let prompts = workspace.path("prompts");
    let observed = prompts.clone();
    let attached = drive_terminal(command(), &["attach", id], false, move |screen| {
        let (marker, keys) = steps.front().copied()?;
        if keys == "\x1a"
            && !std::fs::read_to_string(&observed)
                .ok()?
                .contains("typed prompt")
        {
            return None;
        }
        let end = terminal_prompt(screen, marker)?;
        steps.pop_front();
        Some((end, keys.into()))
    });
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&attached).1;
    assert!(attached.status.success(), "{screen}");
    let prompts = std::fs::read_to_string(prompts).unwrap();
    assert!(
        prompts.contains("first prompt") && prompts.contains("typed prompt"),
        "{prompts}"
    );
    assert!(
        !prompts.contains("/cost") && !prompts.contains("noa-fixture-missing"),
        "{prompts}"
    );
    assert!(!screen.contains("Estimated cost:"), "{screen}");
}

#[test]
fn repl_keybindings_creates_the_personal_file_and_reopens_existing_settings() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let config = state.path("personal");
    let editor = workspace.path("edit-keybindings.sh");
    std::fs::write(
        editor,
        r#"if grep -q 'fixture-persisted' "$1"; then
    printf 'reopened\n' >> invocations
else
    printf '%s\n' '{"bindings":[],"fixture-persisted":true}' > "$1"
    printf 'created\n' >> invocations
fi"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .env("VISUAL", "sh ./edit-keybindings.sh")
        .current_dir(&workspace.0);
    let result = run_on_terminal(
        command,
        &["--plain", "--trust-project-instructions"],
        "/keybindings\n/keybindings\n/exit\n",
    );
    let (stdout, stderr) = text(&result);
    assert!(result.status.success(), "{stderr}");
    assert!(stdout.contains("keybindings.json"), "{stdout}\n{stderr}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("invocations")).unwrap(),
        "created\nreopened\n"
    );
    let path = config.join("keybindings.json");
    assert!(private(&path));
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap(),
        json!({"bindings":[],"fixture-persisted":true})
    );
}
