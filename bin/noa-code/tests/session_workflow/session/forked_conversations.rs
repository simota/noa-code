use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::ffi::OsStr;

#[test]
fn interactive_fork_skill_effort_is_isolated_and_still_works_after_reopening() {
    let workspace = Workspace::new();
    let skill = workspace.path(".claude/skills/check-effort");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Check effort\neffort: xhigh\n---\nCheck at ${CLAUDE_EFFORT}.\n",
    )
    .unwrap();
    let parent_skill = workspace.path(".claude/skills/parent-check");
    std::fs::create_dir_all(&parent_skill).unwrap();
    std::fs::write(
        parent_skill.join("SKILL.md"),
        "---\ndescription: Parent check\nmodel: claude-opus-4-6\neffort: xhigh\n---\nCheck the parent.\n",
    )
    .unwrap();
    let server = FakeAnthropic::serving(vec![
        reply("Finished the parent skill.", "end_turn"),
        tool_batch([("initial-skill", "Skill", json!({"skill":"check-effort"}))]),
        reply("Finished fork.", "end_turn"),
        reply("Finished parent.", "end_turn"),
        tool_batch([("resumed-skill", "Skill", json!({"skill":"check-effort"}))]),
        reply("Finished resumed fork.", "end_turn"),
        reply("Finished parent after restart.", "end_turn"),
    ]);
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let process = || {
        let mut process = noa_code_command(Some(&server), None);
        process
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0);
        process
    };
    let flags = [
        "--trust-project-instructions",
        "--settings",
        r#"{"disableAgentView":true}"#,
        "--model",
        "claude-sonnet-5-5",
        "--effort",
        "medium",
        "--allowedTools=Skill",
    ];
    let output = terminal_sequence_with_stdout(
        process(),
        &flags,
        &[
            ("Enter send", "/parent-check\r"),
            ("Finished the parent skill.", ""),
            ("Enter send", "/fork Check the fixture.\r"),
            ("Background subagent started.", ""),
            ("Background task", ""),
            ("Finished parent.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.code().is_some(), "{screen}");
    assert!(screen.contains("Finished parent."), "{screen}");
    let session = std::fs::read_dir(workspace.path("noa-code/sessions"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("interactive.jsonl");
    let saved = noa_code_agent::Session::read(&session).unwrap();
    assert_eq!(saved.context.turn_model, None);
    assert_eq!(saved.context.turn_effort, None);
    let mut flags = flags.to_vec();
    flags.extend(["--resume", session.to_str().unwrap()]);
    let output = terminal_sequence_with_stdout(
        process(),
        &flags,
        &[
            ("Enter send", "/tasks\r"),
            ("Earlier in this session", "\r"),
            ("Saved subagents", "\r"),
            ("Enter sends a follow-up", "\r"),
            ("Enter reply", "Check the reopened fork.\r"),
            ("Background subagent started.", ""),
            ("Background task", ""),
            ("Finished parent after restart.", ""),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&output);
    assert!(output.status.code().is_some(), "{screen}");
    let requests = server.requests();
    let efforts: Vec<_> = requests
        .iter()
        .map(|request| request["output_config"]["effort"].as_str().unwrap())
        .collect();
    assert_eq!(
        efforts,
        [
            "high", "medium", "xhigh", "medium", "medium", "xhigh", "medium"
        ]
    );
    assert_eq!(requests[0]["model"], "claude-opus-4-6");
    for request in &requests[1..] {
        assert_eq!(request["model"], "claude-sonnet-5-5");
    }
    let messages = |index: usize| requests[index]["messages"].to_string();
    assert!(messages(2).contains("Check at xhigh."));
    assert!(!messages(3).contains("Check at xhigh."));
    assert!(messages(4).contains("Check the reopened fork."));
    assert!(messages(5).contains("resumed-skill"));
    assert!(messages(5).contains("Check at xhigh."));
    assert!(!messages(6).contains("resumed-skill"));
}

#[test]
fn interactive_conversation_forks_resume_from_tasks_after_reopening_the_session() {
    for (agent_view, command) in [(true, "/subtask"), (false, "/fork")] {
        let workspace = Workspace::new();
        let config = workspace.path("config");
        std::fs::create_dir(&config).unwrap();
        let settings = json!({
            "disableAgentView": !agent_view,
            "permissions": {"deny": ["Agent(fork)"]},
            "hooks": {"SubagentStart":[{"matcher":"fork","hooks":[
                {"type":"command","command":"printf 'started\\n' >> fork-started"}
            ]}]},
        })
        .to_string();
        let process = || {
            let mut process = noa_code_command(None, None);
            process
                .current_dir(&workspace.0)
                .env("CLAUDE_CONFIG_DIR", &config)
                .env("XDG_STATE_HOME", &workspace.0)
                .env("ANTHROPIC_API_KEY", "fixture-key")
                .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
                .env_remove("CLAUDE_CODE_DISABLE_AGENT_VIEW");
            process
        };
        let prompt = format!("{command} Review the fixture.\r");
        let output = terminal_sequence_with_stdout(
            process(),
            &["--trust-project-instructions", "--settings", &settings],
            &[
                ("Enter send", &prompt),
                ("Background subagent started.", ""),
                ("Background task", ""),
                ("Enter send", "/tasks\r"),
                ("Enter opens", "\r"),
                ("Enter sends a follow-up", "/btw\r"),
                ("Enter sends a follow-up", "\r"),
                ("Enter reply", "Continue the fixture.\r"),
                ("Background subagent started.", ""),
                ("Background task", ""),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.code().is_some(), "{screen}");
        assert!(screen.contains("Background subagent started."), "{screen}");
        assert!(screen.contains("Use /btw <question>"), "{screen}");
        assert!(
            screen.contains("Follow-up for Review the fixture."),
            "{screen}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace.path("fork-started")).unwrap(),
            "started\nstarted\n"
        );
        let parent = std::fs::read_dir(workspace.path("noa-code/subagents"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let entries: Vec<_> = std::fs::read_dir(parent)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        let metadata = entries
            .iter()
            .find(|path| path.extension() == Some(OsStr::new("json")))
            .unwrap();
        let metadata: Value = serde_json::from_slice(&std::fs::read(metadata).unwrap()).unwrap();
        assert_eq!(metadata["fork_description"], "Review the fixture.");
        let transcript = entries
            .iter()
            .find(|path| path.extension() == Some(OsStr::new("jsonl")))
            .unwrap();
        let before = noa_code_agent::Session::read(transcript).unwrap();
        let session = std::fs::read_dir(workspace.path("noa-code/sessions"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path()
            .join("interactive.jsonl");
        let output = terminal_sequence_with_stdout(
            process(),
            &[
                "--trust-project-instructions",
                "--settings",
                &settings,
                "--resume",
                session.to_str().unwrap(),
            ],
            &[
                ("Enter send", "/tasks\r"),
                ("Earlier in this session", "\r"),
                ("Saved subagents", "\r"),
                ("Enter sends a follow-up", "/btw Where is the setting?\r"),
                ("Enter sends a follow-up", "\r"),
                ("Enter reply", "Continue after restarting.\r"),
                ("Background subagent started.", ""),
                ("Background task", ""),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.code().is_some(), "{screen}");
        assert!(screen.contains("Side question failed:"), "{screen}");
        let id = transcript
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("agent-")
            .unwrap();
        assert!(screen.contains(&format!("Agent ID: {id}")), "{screen}");
        assert!(screen.contains("Continue the fixture."), "{screen}");
        assert_eq!(
            std::fs::read_to_string(workspace.path("fork-started")).unwrap(),
            "started\nstarted\nstarted\n"
        );
        let after = noa_code_agent::Session::read(transcript).unwrap();
        assert!(after.messages.starts_with(&before.messages));
        let prompts: Vec<_> = after
            .messages
            .iter()
            .filter(|message| message.role == noa_code_core::Role::User)
            .flat_map(|message| message.blocks.iter())
            .filter_map(|block| match block {
                noa_code_core::Block::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let initial = format!(
            "<environment>\nworking directory: {}\n</environment>\n\nReview the fixture.",
            workspace.0.display()
        );
        assert_eq!(
            prompts,
            [
                initial.as_str(),
                "Continue the fixture.",
                "Continue after restarting."
            ]
        );

        let before_denial = std::fs::read(transcript).unwrap();
        let mut restricted: Value = serde_json::from_str(&settings).unwrap();
        restricted["permissions"]["deny"]
            .as_array_mut()
            .unwrap()
            .push(json!("Write"));
        let output = terminal_sequence_with_stdout(
            process(),
            &[
                "--trust-project-instructions",
                "--settings",
                &restricted.to_string(),
                "--resume",
                session.to_str().unwrap(),
            ],
            &[
                ("Enter send", "/tasks\r"),
                ("Earlier in this session", "\r"),
                ("Saved subagents", "\r"),
                ("Enter sends a follow-up", "\r"),
                ("Enter reply", "Do not add this prompt.\r"),
                (
                    "Cannot resume this fork because its permission settings have changed.",
                    "",
                ),
                ("Enter send", "/exit\r"),
            ],
            true,
        );
        let (_, screen) = text(&output);
        assert!(output.status.code().is_some(), "{screen}");
        assert!(
            screen
                .contains("Cannot resume this fork because its permission settings have changed."),
            "{screen}"
        );
        assert_eq!(std::fs::read(transcript).unwrap(), before_denial);
    }
}
