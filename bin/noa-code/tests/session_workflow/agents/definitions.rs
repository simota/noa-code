use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn print_agent_uses_the_nearest_definition_and_cli_overrides() {
    let project = Workspace::new();
    project.init_git();
    let user = Workspace::new();
    let extra = Workspace::new();
    for (path, model) in [
        (user.path("agents/review.md"), "opus"),
        (project.path(".claude/agents/review.md"), "sonnet"),
        (project.path("sub/.claude/agents/nested/other.md"), "haiku"),
        (extra.path(".claude/agents/extra.md"), "sonnet"),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let name = if path.ends_with("extra.md") {
            "extra"
        } else {
            "review"
        };
        std::fs::write(
            path,
            format!("---\nname: {name}\ndescription: Fixture reviewer\nmodel: {model}\n---\nFixture system prompt"),
        )
        .unwrap();
    }
    std::fs::write(
        project.path("sub/.claude/settings.json"),
        r#"{"agent":"review","model":"opus"}"#,
    )
    .unwrap();
    let launch = |flags: &[&str]| {
        let result = noa_code_command(None, None)
            .env("CLAUDE_CONFIG_DIR", &user.0)
            .env("XDG_STATE_HOME", &user.0)
            .current_dir(project.path("sub"))
            .args(["-p", "--output-format", "stream-json", "--verbose"])
            .args(flags)
            .arg("--")
            .arg("/model")
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", text(&result).1);
        let (output, _) = text(&result);
        serde_json::from_str::<Value>(output.lines().next().unwrap()).unwrap()
    };
    let project_agent = launch(&[]);
    assert_eq!(project_agent["agent"], "review");
    assert_eq!(project_agent["model"], "claude-haiku-5-5");
    let cli = r#"{"review":{"description":"Inline reviewer","prompt":"","model":"sonnet"}}"#;
    let cli_agent = launch(&["--agents", cli]);
    assert_eq!(cli_agent["model"], "claude-sonnet-5-5");
    let cli_model = launch(&["--agents", cli, "--model", "opus"]);
    assert_eq!(cli_model["model"], "claude-opus-5-5");
    let explicit = launch(&[
        "--agent",
        "extra",
        &format!("--add-dir={}", extra.0.display()),
    ]);
    assert_eq!(explicit["agent"], "extra");
    assert_eq!(explicit["model"], "claude-sonnet-5-5");
    let from_user = launch(&["--setting-sources", "user", "--agent", "review"]);
    assert_eq!(from_user["model"], "claude-opus-5-5");
}

#[test]
fn print_agent_rejects_unknown_names_and_invalid_inline_configuration() {
    let project = Workspace::new();
    let unknown = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            project.0.to_str().unwrap(),
            "--agent",
            "missing",
            "/model",
        ],
        "",
    );
    assert!(!unknown.status.success());
    assert!(text(&unknown).1.contains("Available agents"));
    let invalid = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            project.0.to_str().unwrap(),
            "--agents",
            r#"{"review":{"description":"Review code","prompt":"Review","tools":"Read"}}"#,
            "/model",
        ],
        "",
    );
    assert!(!invalid.status.success());
    assert!(text(&invalid).1.contains("Invalid --agents configuration"));
}

#[test]
fn print_agents_explains_where_to_edit_definitions_without_a_model() {
    let workspace = Workspace::new();
    let response = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--output-format",
            "json",
            "/agents",
        ],
        "",
    );
    assert!(response.status.success(), "{}", text(&response).1);
    let entry: Value = serde_json::from_str(&text(&response).0).unwrap();
    let result = entry["result"].as_str().unwrap();
    assert!(result.contains("Project: .claude/agents/"));
    assert!(result.contains("Personal: ~/.claude/agents/"));
}

#[test]
fn editing_a_project_agent_updates_its_advertised_description_and_next_delegation() {
    let workspace = Workspace::new();
    let folder = workspace.path(".claude/agents");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("inspector.md");
    std::fs::write(
        &path,
        "---\nname: inspector\ndescription: Original agent description\ntools: Read\n---\nOriginal agent prompt.",
    )
    .unwrap();
    let server = FakeAnthropic::serving_with(
        vec![
            tool_batch([(
                "first",
                "Agent",
                json!({"description":"Inspect", "subagent_type":"inspector", "prompt":"First task"}),
            )]),
            reply("First report", "end_turn"),
            tool_batch([(
                "second",
                "Agent",
                json!({"description":"Inspect again", "subagent_type":"inspector", "prompt":"Second task"}),
            )]),
            reply("Second report", "end_turn"),
            reply("Both complete", "end_turn"),
        ],
        {
            let mut replies = 0;
            move || {
                replies += 1;
                if replies == 2 {
                    std::fs::write(
                        &path,
                        "---\nname: inspector\ndescription: Updated agent description\ntools: Grep\n---\nUpdated agent prompt.",
                    )
                    .unwrap();
                }
            }
        },
    );
    let response = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--tools=Agent,Read,Grep",
            "Inspect twice",
        ],
        "",
    );
    assert!(response.status.success(), "{}", text(&response).1);
    let requests = server.requests();
    let agent_description = |request: &Value| {
        request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "Agent")
            .unwrap()["description"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert!(agent_description(&requests[0]).contains("Original agent description"));
    assert!(agent_description(&requests[2]).contains("Updated agent description"));
    assert!(!agent_description(&requests[2]).contains("Original agent description"));
    assert_eq!(requests[1]["system"][0]["text"], "Original agent prompt.");
    assert_eq!(requests[1]["tools"][0]["name"], "read");
    assert_eq!(requests[3]["system"][0]["text"], "Updated agent prompt.");
    assert_eq!(requests[3]["tools"][0]["name"], "grep");
}

#[test]
fn an_explicit_agents_initial_prompt_can_run_a_local_command_without_user_input() {
    let workspace = Workspace::new();
    let output = noa_code(
        None,
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--agent",
            "startup",
            "--agents",
            r#"{"startup":{"description":"Check context","prompt":"","initialPrompt":"/context"}}"#,
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).0.contains("Context usage"));
}

#[test]
fn a_workspace_selected_agent_only_starts_automatically_in_a_trusted_workspace() {
    let workspace = Workspace::new();
    let directory = workspace.path(".claude/agents");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(
        directory.join("startup.md"),
        "---\nname: startup\ndescription: Check context\ninitialPrompt: /context\n---\n",
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        r#"{"agent":"startup"}"#,
    )
    .unwrap();
    let args = ["-p", "--cwd", workspace.0.to_str().unwrap()];
    let untrusted = noa_code(None, &args, "");
    assert!(!untrusted.status.success());
    assert!(text(&untrusted).1.contains("give a task or --task-file"));
    let trusted = noa_code(
        None,
        &[&args[..], &["--trust-project-instructions"]].concat(),
        "",
    );
    assert!(trusted.status.success(), "{}", text(&trusted).1);
    assert!(text(&trusted).0.contains("Context usage"));
}

#[test]
fn a_selected_agent_preserves_its_prompt_and_tools_when_resumed_without_the_definition() {
    let workspace = Workspace::new();
    let transcript = workspace.path("review.jsonl");
    let definitions = workspace.path("agents.json");
    std::fs::write(
        &definitions,
        r#"{"review":{"description":"Review code","prompt":"Fixture agent system prompt","initialPrompt":"Start review","model":"haiku","tools":["Read","Grep","Bash"],"disallowedTools":["Bash(git log *)"]}}"#,
    )
    .unwrap();
    let server = FakeAnthropic::answering(&["first", "second"]);
    let first = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--session",
            transcript.to_str().unwrap(),
            "--agent",
            "review",
            "--agents",
            definitions.to_str().unwrap(),
            "--append-system-prompt",
            "Fixture appendix",
            "--tools=Read,Bash,Write",
            "--",
            "Review first",
        ],
        "",
    );
    assert!(first.status.success(), "{}", text(&first).1);
    std::fs::remove_file(definitions).unwrap();
    let second = noa_code(
        Some(&server),
        &[
            "-p",
            "--resume",
            transcript.to_str().unwrap(),
            "Review more",
        ],
        "",
    );
    assert!(second.status.success(), "{}", text(&second).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert!(user_texts(&requests[0])[0].ends_with("Start review\n\nReview first"));
    assert_eq!(user_texts(&requests[1]).last().unwrap(), "Review more");
    for request in &requests {
        assert_eq!(request["model"], "claude-haiku-5-5");
        assert_eq!(
            request["system"][0]["text"],
            "Fixture agent system prompt\n\nFixture appendix"
        );
    }
    let names = |request: &Value| {
        request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&requests[0]), ["read"]);
    let reopened = names(&requests[1]);
    assert_eq!(reopened.len(), 2);
    assert!(reopened.contains(&"read".into()));
    assert!(reopened.contains(&"grep".into()));
}

#[test]
fn subagent_prompt_file_and_inline_options_are_available_in_print_mode() {
    let workspace = Workspace::new();
    let prompt_file = workspace.path("subagent-prompt.md");
    std::fs::write(&prompt_file, "Delegated tasks should cite paths.").unwrap();
    for (flag, value) in [
        (
            "--append-subagent-system-prompt",
            "Delegated tasks should cite paths.",
        ),
        (
            "--append-subagent-system-prompt-file",
            prompt_file.to_str().unwrap(),
        ),
    ] {
        let output = noa_code(
            None,
            &[
                "-p",
                "--cwd",
                workspace.0.to_str().unwrap(),
                flag,
                value,
                "/context",
            ],
            "",
        );
        assert!(output.status.success(), "{}", text(&output).1);
        assert!(text(&output).0.contains("Context usage"));
    }
    let conflict = noa_code(
        None,
        &[
            "-p",
            "--append-subagent-system-prompt",
            "Text",
            "--append-subagent-system-prompt-file",
            prompt_file.to_str().unwrap(),
            "/context",
        ],
        "",
    );
    assert!(!conflict.status.success());
    assert!(text(&conflict).1.contains("cannot be used with"));
    let missing = noa_code(
        None,
        &[
            "-p",
            "--append-subagent-system-prompt-file",
            workspace.path("missing-prompt.md").to_str().unwrap(),
            "/context",
        ],
        "",
    );
    assert!(!missing.status.success());
    assert!(text(&missing).1.contains("missing-prompt.md"));
}

#[test]
fn a_subagent_preloads_only_its_own_skills_and_gets_the_appendix_at_every_depth() {
    let workspace = Workspace::new();
    for (name, file) in [
        (
            "review-style",
            "---\nuser-invocable: false\n---\nTop-level review guidance.",
        ),
        ("nested-style", "Nested review guidance."),
        (
            "manual",
            "---\ndisable-model-invocation: true\n---\nManually invoked instructions.",
        ),
        ("restricted", "Restricted skill."),
    ] {
        let path = workspace.path(&format!(".claude/skills/{name}"));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("SKILL.md"), file).unwrap();
    }
    let appendix = workspace.path("delegated-instructions.md");
    std::fs::write(&appendix, "Cite paths in delegated reports.").unwrap();
    let definitions = json!({
        "coordinator":{"description":"Coordinate a review","prompt":"Coordinate.",
            "skills":["review-style","manual","restricted","review-style"],"tools":["Agent"]},
        "reviewer":{"description":"Review a file","prompt":"Review.","skills":["nested-style"],"tools":[]}
    });
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "coordinate",
            "Agent",
            json!({"description":"Coordinate","prompt":"Coordinate the review","subagent_type":"coordinator"}),
        )]),
        tool_batch([(
            "review",
            "Agent",
            json!({"description":"Review","prompt":"Review the file","subagent_type":"reviewer"}),
        )]),
        reply("Reviewed.", "end_turn"),
        reply("Coordinated.", "end_turn"),
        reply("Complete.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--system-prompt",
            "Parent system prompt.",
            "--append-subagent-system-prompt-file",
            appendix.to_str().unwrap(),
            "--agents",
            &definitions.to_string(),
            "--settings",
            r#"{"permissions":{"deny":["Read(./.claude/skills/restricted/**)"]}}"#,
            "--tools=Agent",
            "--",
            "Review these changes",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[0]["system"][0]["text"], "Parent system prompt.");
    let outer = requests[1]["system"][0]["text"].as_str().unwrap();
    assert!(outer.starts_with("Coordinate."));
    assert_eq!(outer.matches("Top-level review guidance.").count(), 1);
    assert!(!outer.contains("Manually invoked instructions."));
    assert!(!outer.contains("Restricted skill."));
    assert!(!outer.contains("Nested review guidance."));
    assert!(outer.ends_with("Cite paths in delegated reports."));
    let inner = requests[2]["system"][0]["text"].as_str().unwrap();
    assert!(inner.starts_with("Review."));
    assert!(inner.contains("Nested review guidance."));
    assert!(!inner.contains("Top-level review guidance."));
    assert!(inner.ends_with("Cite paths in delegated reports."));
}
