use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::PathBuf;

#[test]
fn print_agent_memory_enables_file_tools_and_uses_the_profile_scope() {
    const USER_MEMORY: &str = "config/agent-memory";
    for (scope, base, enabled, process_env, settings_env, expected_enabled) in [
        ("user", USER_MEMORY, true, None, None, true),
        (
            "project",
            "nested/.claude/agent-memory",
            true,
            None,
            None,
            true,
        ),
        (
            "local",
            "nested/.claude/agent-memory-local",
            true,
            None,
            None,
            true,
        ),
        ("user", USER_MEMORY, false, None, None, false),
        ("user", USER_MEMORY, false, Some("0"), None, true),
        ("user", USER_MEMORY, false, Some(" FaLsE "), None, true),
        ("user", USER_MEMORY, false, Some("no"), None, true),
        ("user", USER_MEMORY, false, Some("off"), None, true),
        ("user", USER_MEMORY, false, Some(""), None, false),
        ("user", USER_MEMORY, true, Some("unexpected"), None, true),
        ("user", USER_MEMORY, true, Some("1"), None, false),
        ("user", USER_MEMORY, true, Some("0"), Some("1"), false),
        ("user", USER_MEMORY, false, Some("1"), Some("0"), true),
    ] {
        let workspace = Workspace::new();
        workspace.init_git();
        let cwd = workspace.path("nested");
        let definitions = cwd.join(".claude/agents");
        let config = workspace.path("config");
        std::fs::create_dir_all(&definitions).unwrap();
        std::fs::create_dir(&config).unwrap();
        std::fs::write(definitions.join("reviewer.md"), format!(
            "---\nname: reviewer\ndescription: Review files\nmemory: {scope}\ntools: Grep\ndisallowedTools: Edit\n---\nReview files."
        )).unwrap();
        let trust =
            json!({"projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":true}}});
        std::fs::write(config.join(".claude.json"), trust.to_string()).unwrap();
        let mut settings = json!({"autoMemoryEnabled":enabled});
        if let Some(value) = settings_env {
            settings["env"] = json!({"CLAUDE_CODE_DISABLE_AUTO_MEMORY":value});
        }
        let settings = settings.to_string();
        let mut command = noa_code_command(None, None);
        if let Some(value) = process_env {
            command.env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", value);
        } else {
            command.env_remove("CLAUDE_CODE_DISABLE_AUTO_MEMORY");
        }
        let output = command
            .current_dir(&cwd)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--agent",
                "reviewer",
                "--settings",
                &settings,
                "/context all",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let events = String::from_utf8(output.stdout).unwrap();
        let init = events
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|event| event["subtype"] == "init")
            .unwrap();
        let mut tools = init["tools"].as_array().unwrap().clone();
        tools.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        let expected = if expected_enabled {
            json!(["Grep", "Read", "Write"])
        } else {
            json!(["Grep"])
        };
        assert_eq!(
            json!(tools),
            expected,
            "{scope}: {process_env:?} {settings_env:?}"
        );
        assert_eq!(
            workspace.path(base).join("reviewer").is_dir(),
            expected_enabled,
            "{scope}"
        );
    }
}

#[test]
fn interactive_memory_toggle_saves_the_preference_under_an_environment_override() {
    for (env, initial_enabled, initial, toggled) in [
        ("0", true, "Auto memory on", "Auto memory off"),
        ("1", false, "Auto memory off", "Auto memory on"),
    ] {
        let workspace = Workspace::new();
        let config = workspace.path("config");
        std::fs::create_dir(&config).unwrap();
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", env)
            .env_remove("CLAUDECODE");
        let settings = json!({"autoMemoryEnabled":!initial_enabled}).to_string();
        let output = terminal_sequence_with_stdout(
            command,
            &["--trust-project-instructions", "--settings", &settings],
            &[
                ("Enter send", "/memory\r"),
                (initial, "\x1b[A\r"),
                (toggled, "\x1b"),
                ("Enter send", "/memory\r"),
                (initial, "\x1b"),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.success(), "{screen}");
        let preferences: Value =
            serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
        assert_eq!(preferences["autoMemoryEnabled"], !initial_enabled);
    }
}

#[test]
fn interactive_memory_edits_project_instructions_toggles_and_opens_its_folder() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let bin = workspace.path("bin");
    std::fs::create_dir(&bin).unwrap();
    let opener = bin.join(if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    });
    noa_code_tools::subprocess::write_executable(
        &opener,
        "#!/bin/sh\nprintf '%s' \"$1\" > opened-memory-folder\n",
    )
    .unwrap();
    let paths = std::iter::once(bin)
        .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))
        .collect::<Vec<_>>();
    std::fs::write(
        config.join("settings.json"),
        r#"{"alwaysThinkingEnabled":false}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("CLAUDE_CODE_PROJECT_DIR_NAME", "shared-work")
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm")
        .env_remove("CLAUDE_CODE_DISABLE_AUTO_MEMORY")
        .env_remove("VISUAL")
        .env(
            "EDITOR",
            "sh -c 'printf fixture-instructions > \"$1\"' fixture-editor",
        );
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            r#"{"autoMemoryEnabled":true}"#,
        ],
        &[
            ("Enter send", "/memory\r"),
            ("not created yet · this project", ""),
            ("Open auto memory folder", "\x1b[B\x1b[B\r"),
            ("Enter send", "/memory\r"),
            ("Auto memory on", "\x1b[A\r"),
            ("Auto memory off", "\x1b[B\x1b[B\r"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        std::fs::read_to_string(workspace.path("CLAUDE.md")).unwrap(),
        "fixture-instructions"
    );
    assert_eq!(
        PathBuf::from(std::fs::read_to_string(workspace.path("opened-memory-folder")).unwrap()),
        config
            .join("projects/shared-work/memory")
            .canonicalize()
            .unwrap()
    );
    let settings: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert_eq!(
        settings,
        json!({"alwaysThinkingEnabled":false,"autoMemoryEnabled":false})
    );
}
