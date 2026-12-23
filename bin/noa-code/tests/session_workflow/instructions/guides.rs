use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn trusted_workspace_guides_reach_the_model_and_are_retained_on_resume() {
    let workspace = Workspace::new();
    workspace.init_git();
    let app = workspace.path("app");
    let session = workspace.path("session.jsonl");
    std::fs::create_dir(&app).unwrap();
    std::fs::write(workspace.path("CLAUDE.md"), "repository instructions").unwrap();
    std::fs::write(app.join("CLAUDE.local.md"), "directory instructions").unwrap();
    let server = FakeAnthropic::answering(&["Default.", "First.", "Resumed."]);
    let cwd = app.to_str().unwrap();
    let default = noa_code(Some(&server), &["-p", "--cwd", cwd, "default task"], "");
    assert!(default.status.success(), "{}", text(&default).1);
    let first = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            cwd,
            "--trust-project-instructions",
            "--session",
            session.to_str().unwrap(),
            "first task",
        ],
        "",
    );
    assert!(first.status.success(), "{}", text(&first).1);
    std::fs::write(workspace.path("CLAUDE.md"), "changed instructions").unwrap();
    let resumed = noa_code(
        Some(&server),
        &[
            "-p",
            "--resume",
            session.to_str().unwrap(),
            "--trust-project-instructions",
            "next task",
        ],
        "",
    );
    assert!(resumed.status.success(), "{}", text(&resumed).1);

    let requests = server.requests();
    assert_eq!(
        requests[0]["system"][0]["text"],
        noa_code_agent::SIMPLE_HARNESS_PROMPT
    );
    let sent = requests[1]["system"][0]["text"].as_str().unwrap();
    assert!(
        sent.find("repository instructions").unwrap()
            < sent.find("directory instructions").unwrap()
    );
    assert_eq!(requests[2]["system"][0]["text"], sent);
}

#[test]
fn personal_instructions_reach_the_model_and_remain_unchanged_on_resume() {
    let workspace = Workspace::new();
    let project = workspace.path("project");
    let config = workspace.path("config");
    let state = workspace.path("state");
    let session = workspace.path("session.jsonl");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(&config).unwrap();
    std::fs::write(project.join("CLAUDE.md"), "Workspace guide").unwrap();
    let personal = config.join("CLAUDE.md");
    std::fs::write(&personal, "Personal guide").unwrap();
    let server = FakeAnthropic::answering(&["First.", "Resumed.", "No guides."]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_STATE_HOME", &state)
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .arg("-p");
        command
    };
    let initial = command()
        .args(["--disable-slash-commands", "--system-prompt", "Custom base"])
        .arg("--session")
        .arg(&session)
        .arg("first task")
        .output()
        .unwrap();
    assert!(initial.status.success(), "{}", text(&initial).1);
    std::fs::write(personal, "Changed personal guide").unwrap();

    let resumed = command()
        .arg("--resume")
        .arg(&session)
        .arg("next task")
        .output()
        .unwrap();
    assert!(resumed.status.success(), "{}", text(&resumed).1);
    let journal = std::fs::read(&session).unwrap();
    let unavailable = command()
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
        .arg("--resume")
        .arg(&session)
        .arg("next task")
        .output()
        .unwrap();
    assert!(!unavailable.status.success());
    assert!(text(&unavailable).1.contains("use --handoff"));
    assert_eq!(std::fs::read(&session).unwrap(), journal);
    let disabled = command()
        .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1")
        .args(["--trust-project-instructions", "disable guides"])
        .output()
        .unwrap();
    assert!(disabled.status.success(), "{}", text(&disabled).1);

    let requests = server.requests();
    let fresh = requests[0]["system"][0]["text"].as_str().unwrap();
    assert!(fresh.starts_with("Custom base\n\n"));
    assert!(fresh.contains("Personal guide"));
    assert!(!fresh.contains("Workspace guide"));
    assert_eq!(requests[1]["system"][0]["text"], fresh);
    assert_eq!(
        requests[2]["system"][0]["text"],
        noa_code_agent::SIMPLE_HARNESS_PROMPT
    );
}

#[test]
fn setting_sources_select_guides_and_skills_without_disabling_slash_commands() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    let project = workspace.path("project");
    for (path, body) in [
        ("config/CLAUDE.md", "Personal guide"),
        ("config/skills/check/SKILL.md", "Personal check $ARGUMENTS"),
        ("project/CLAUDE.md", "Project guide"),
        ("project/CLAUDE.local.md", "Local guide"),
        (
            "project/.claude/skills/check/SKILL.md",
            "Project check $ARGUMENTS",
        ),
    ] {
        let path = workspace.path(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let server = FakeAnthropic::answering(&["First.", "Second.", "Third."]);
    for (sources, prompt) in [
        ("project", "/check project"),
        ("user, local", "/check personal"),
        ("", "/check literal"),
    ] {
        let output = noa_code_command(Some(&server), None)
            .current_dir(&project)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_CONFIG_HOME", &config)
            .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
            .args([
                "-p",
                "--no-session-persistence",
                "--trust-project-instructions",
                "--setting-sources",
                sources,
                prompt,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    }
    let requests = server.requests();
    let first = requests[0]["system"][0]["text"].as_str().unwrap();
    assert!(first.contains("Project guide") && !first.contains("Local guide"));
    assert!(!first.contains("Personal guide"));
    assert!(user_texts(&requests[0])[0].contains("Project check project"));
    let second = requests[1]["system"][0]["text"].as_str().unwrap();
    assert!(second.contains("Personal guide") && second.contains("Local guide"));
    assert!(!second.contains("Project guide"));
    assert!(user_texts(&requests[1])[0].contains("Personal check personal"));
    assert_eq!(
        requests[2]["system"][0]["text"],
        noa_code_agent::SIMPLE_HARNESS_PROMPT
    );
    assert!(user_texts(&requests[2])[0].ends_with("/check literal"));
}

#[test]
fn invalid_setting_sources_fail_before_opening_a_provider() {
    let output = noa_code(None, &["-p", "--setting-sources", "user,", "task"], "");
    assert!(!output.status.success());
    assert!(text(&output).1.contains("Invalid setting source"));
}

#[test]
fn response_language_follows_settings_precedence_without_changing_saved_prompts() {
    let workspace = Workspace::new();
    let personal = Workspace::new();
    let session = workspace.path("language.jsonl");
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"language":"日本語"}"#,
    )
    .unwrap();
    std::fs::write(
        personal.path("settings.json"),
        r#"{"language":"français","autoMemoryEnabled":false}"#,
    )
    .unwrap();
    let server = FakeAnthropic::answering(&["First answer.", "Second answer.", "Third answer."]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &personal.0)
            .env("XDG_STATE_HOME", &personal.0);
        command
    };
    let first = command()
        .args(["-p", "--trust-project-instructions", "--session"])
        .arg(&session)
        .args(["--system-prompt", "Custom base prompt.", "First question."])
        .output()
        .unwrap();
    assert!(first.status.success(), "{}", text(&first).1);
    let prefix = std::fs::read(&session).unwrap();
    let second = command()
        .args(["-p", "--resume"])
        .arg(&session)
        .args([
            "--settings",
            r#"{"language":"Català de prova"}"#,
            "Second question.",
        ])
        .output()
        .unwrap();
    assert!(second.status.success(), "{}", text(&second).1);
    let third = command()
        .args(["-p", "--resume"])
        .arg(&session)
        .args(["--setting-sources", "user", "Third question."])
        .output()
        .unwrap();
    assert!(third.status.success(), "{}", text(&third).1);

    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    for (request, language) in requests
        .iter()
        .zip(["日本語", "Català de prova", "français"])
    {
        assert_eq!(request["system"].as_array().unwrap().len(), 2);
        assert_eq!(request["system"][0], requests[0]["system"][0]);
        assert_eq!(request["system"][0]["text"], "Custom base prompt.");
        assert_eq!(
            request["system"][1]["text"],
            format!("Use {language:?} as the default language for replies.")
        );
    }
    assert!(std::fs::read(&session).unwrap().starts_with(&prefix));
    assert_eq!(
        noa_code_agent::Session::read(&session)
            .unwrap()
            .config
            .system,
        "Custom base prompt."
    );
}

#[test]
fn response_language_reaches_delegated_agents_with_their_own_prompts() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "language-child",
            "Agent",
            json!({"description":"Inspect a file","prompt":"State what you see","subagent_type":"reader"}),
        )]),
        reply("Child report.", "end_turn"),
        reply("Parent report.", "end_turn"),
    ]);
    let child =
        json!({"reader":{"description":"Inspect a file","prompt":"Read-only report.","tools":[]}});
    let output = noa_code_command(Some(&server), None)
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", workspace.path("language-config"))
        .env("XDG_STATE_HOME", &workspace.0)
        .args([
            "-p",
            "--tools=Agent",
            "--system-prompt",
            "Parent report prompt.",
            "--settings",
            r#"{"language":"日本語","autoMemoryEnabled":false}"#,
            "--agents",
            &child.to_string(),
            "Delegate a read-only report.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1]["system"][0]["text"], "Read-only report.");
    for request in [&requests[0], &requests[2]] {
        assert_eq!(request["system"][0]["text"], "Parent report prompt.");
    }
    for request in &requests {
        assert_eq!(request["system"].as_array().unwrap().len(), 2);
        assert_eq!(
            request["system"][1]["text"],
            "Use \"日本語\" as the default language for replies."
        );
    }
}
