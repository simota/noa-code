use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Stdio;

#[test]
fn inline_skill_effort_is_scoped_to_an_approved_slash_prompt() {
    use noa_code_agent::Session;

    let workspace = Workspace::new();
    let folder = workspace.path(".claude/skills/check-fixture");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        concat!(
            "---\ndescription: Check a fixture\neffort: xhigh\nallowed-tools: Bash(printf *)\n---\n",
            "Body effort: ${CLAUDE_EFFORT}. Arguments: $ARGUMENTS.\n",
            "!`printf 'shell-effort=%s' '${CLAUDE_EFFORT}'`\n",
            "!`printf 'literal-effort=%s' '${CLAUDE_'EFFORT'}'`\n",
        ),
    )
    .unwrap();
    let path = workspace.path("session.jsonl");
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[
        {"type":"command","command":"cat > submitted.json"}
    ]}]}})
    .to_string();
    for (session, prompt, expected) in [
        (
            "--session",
            "/check-fixture test=${CLAUDE_EFFORT}",
            Some("xhigh"),
        ),
        ("--resume", "Follow up", None),
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .args(["-p", "--model", "claude-sonnet-5-5", "--effort", "medium"])
            .args(["--settings", &settings, session])
            .arg(&path)
            .arg(prompt)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let saved =
            Session::read(&path).unwrap_or_else(|error| panic!("{error}: {}", text(&output).1));
        assert_eq!(saved.config.effort, "medium");
        let input = saved.task_inputs.last().unwrap().as_ref().unwrap();
        assert_eq!(input.text, prompt, "{}", text(&output).1);
        assert_eq!(input.turn_effort.as_deref(), expected);
        let hook: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("submitted.json")).unwrap())
                .unwrap();
        assert_eq!(hook["prompt"], prompt);
        if expected.is_some() {
            let content = noa_code_agent::response_text(&saved.messages[0].blocks);
            assert!(
                content.contains("Body effort: xhigh. Arguments: test=xhigh."),
                "{content}"
            );
            assert!(content.contains("shell-effort=xhigh"), "{content}");
            assert!(
                content.contains("literal-effort=${CLAUDE_EFFORT}"),
                "{content}"
            );
        }
    }
}

#[test]
fn slash_skill_effort_substitution_uses_environment_and_fork_model_limits() {
    let workspace = Workspace::new();
    let agents = workspace.path(".claude/agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("check-profile.md"),
        "---\nname: check-profile\ndescription: Check the fixture\nmodel: claude-opus-4-6\neffort: low\n---\nCheck the fixture.\n",
    )
    .unwrap();
    for (name, config) in [
        ("inline-check", ""),
        ("fork-check", "context: fork\nmodel: claude-opus-4-6\n"),
        ("profile-check", "context: fork\nagent: check-profile\n"),
    ] {
        let directory = workspace.path(".claude/skills").join(name);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(
            directory.join("SKILL.md"),
            format!(
                "---\ndescription: Check effort\n{config}effort: xhigh\nallowed-tools: Bash\n---\n!`printf '%s' '${{CLAUDE_EFFORT}}' > chosen; exit 7`\n"
            ),
        )
        .unwrap();
    }
    for (skill, environment, settings, expected) in [
        ("inline-check", "low", "{}", "low"),
        ("inline-check", "auto", "{}", "high"),
        (
            "inline-check",
            "",
            r#"{"maxEffortLevel":"medium"}"#,
            "medium",
        ),
        ("fork-check", "", "{}", "high"),
        ("profile-check", "", "{}", "xhigh"),
    ] {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", workspace.path("config"))
            .env("XDG_STATE_HOME", workspace.path("state"))
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("CLAUDE_CODE_EFFORT_LEVEL", environment)
            .args([
                "-p",
                "--model",
                "claude-sonnet-5-5",
                "--effort",
                "medium",
                "--settings",
                settings,
                "--no-session-persistence",
                "--output-format",
                "json",
            ])
            .arg(format!("/{skill}"))
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let (stdout, stderr) = text(&output);
        assert!(
            stdout.contains("Shell command failed"),
            "{stdout}\n{stderr}"
        );
        let chosen = workspace.path("chosen");
        assert_eq!(
            std::fs::read_to_string(&chosen).unwrap(),
            expected,
            "{skill}"
        );
        std::fs::remove_file(chosen).unwrap();
    }
}

#[test]
fn sdk_inline_skill_effort_reaches_the_model_and_respects_environment() {
    let workspace = Workspace::new();
    let folder = workspace.path(".claude/skills/check-fixture");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        "---\ndescription: Check a fixture\neffort: xhigh\n---\nInstructions for the fixture.\n",
    )
    .unwrap();
    for (settings, expected) in [
        (json!({}), ["xhigh", "medium"]),
        (
            json!({"env":{"CLAUDE_CODE_EFFORT_LEVEL":"low"}}),
            ["low", "low"],
        ),
    ] {
        let server = FakeAnthropic::answering(&["Checked", "Followed up"]);
        let mut stream = PrintStream::start_with(
            &workspace,
            &server,
            &[
                "--no-session-persistence",
                "--model",
                "claude-sonnet-5-5",
                "--effort",
                "medium",
                "--settings",
                &settings.to_string(),
            ],
        );
        for prompt in ["/check-fixture", "Follow up"] {
            stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
            let event = stream.until("result");
            assert_eq!(event["is_error"], false, "{event}");
        }
        stream.finish();
        let requests = server.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(
            requests[0]["messages"]
                .to_string()
                .contains("Instructions for the fixture.")
        );
        for (request, level) in requests.iter().zip(expected) {
            assert_eq!(request["output_config"]["effort"], level, "{request}");
        }
    }
}

#[test]
fn sdk_slash_skill_uses_its_model_for_one_turn_and_respects_model_policy() {
    use noa_code_agent::Session;

    for (policy, slash_model, slash_effort) in [
        (json!({}), "claude-opus-4-6", "high"),
        (
            json!({"availableModels":["claude-sonnet-5-5"]}),
            "claude-sonnet-5-5",
            "xhigh",
        ),
    ] {
        let workspace = Workspace::new();
        let folder = workspace.path(".claude/skills/model-fixture");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\ndescription: Check the model\nmodel: claude-opus-4-6\neffort: xhigh\n---\nCheck at ${CLAUDE_EFFORT}.\n",
        )
        .unwrap();
        let server = FakeAnthropic::serving(vec![
            reply("Checked slash skill.", "end_turn"),
            tool_batch([("check-model", "Skill", json!({"skill":"model-fixture"}))]),
            reply("Checked tool skill.", "end_turn"),
            reply("Finished follow-up.", "end_turn"),
        ]);
        let path = workspace.path("session.jsonl");
        let mut stream = PrintStream::start_with(
            &workspace,
            &server,
            &[
                "--model",
                "claude-sonnet-5-5",
                "--effort",
                "medium",
                "--allowedTools=Skill",
                "--settings",
                &policy.to_string(),
                "--session",
                path.to_str().unwrap(),
            ],
        );
        for (prompt, turn_model) in [
            (
                "/model-fixture",
                (slash_model != "claude-sonnet-5-5").then_some(slash_model),
            ),
            ("Use the Skill tool.", None),
            ("Follow up.", None),
        ] {
            stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
            let result = stream.until("result");
            assert_eq!(result["is_error"], false, "{result}");
            let saved = Session::read(&path).unwrap();
            assert_eq!(saved.config.model, "claude-sonnet-5-5");
            assert_eq!(saved.config.effort, "medium");
            assert_eq!(saved.context.turn_model.as_deref(), turn_model);
        }
        stream.finish();
        let requests = server.requests();
        assert_eq!(requests.len(), 4, "{requests:?}");
        for (request, (model, effort)) in requests.iter().zip([
            (slash_model, slash_effort),
            ("claude-sonnet-5-5", "medium"),
            ("claude-sonnet-5-5", "xhigh"),
            ("claude-sonnet-5-5", "medium"),
        ]) {
            assert_eq!(request["model"], model, "{request}");
            assert_eq!(request["output_config"]["effort"], effort, "{request}");
        }
        assert!(
            requests[0]["messages"]
                .to_string()
                .contains(&format!("Check at {slash_effort}."))
        );
        assert!(
            requests[2]["messages"]
                .to_string()
                .contains("Check at xhigh.")
        );
    }
}

#[test]
fn sdk_restores_the_slash_skill_selection_after_a_background_notice_and_restart() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, SessionResume, TaskInput};
    use noa_code_core::{Block, Message, Role};

    let workspace = Workspace::new();
    let path = workspace.path("interrupted-skill.jsonl");
    let mut journal = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "default".into(),
            compaction: false,
            system: "Fixture.".into(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    let prompt = "Continue the already rendered skill.";
    let notice = "<task-notification>\nBackground fixture finished.\n</task-notification>";
    journal.set_next_task_with_model(
        Some(TaskInput {
            text: "/model-fixture".into(),
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: Some("xhigh".into()),
            invoked_skills: Vec::new(),
        }),
        Some("claude-opus-4-6".into()),
    );
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text(prompt.into())],
            },
            None,
        )
        .unwrap();
    journal.working_model_recorder()("claude-sonnet-5-5", "medium", Some("low")).unwrap();
    journal
        .append_background_notification(&Message {
            role: Role::User,
            blocks: vec![Block::Text(notice.into())],
        })
        .unwrap();
    drop(journal);
    SessionResume::open(&path)
        .unwrap()
        .record_termination(true)
        .unwrap();
    let saved_prefix = std::fs::read(&path).unwrap();

    let server = FakeAnthropic::answering(&["Resumed skill.", "Reviewed follow-up."]);
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--resume",
            path.to_str().unwrap(),
            "--settings",
            r#"{"env":{"CLAUDE_CODE_RESUME_INTERRUPTED_TURN":"1"}}"#,
        ],
    );
    stream.send(json!({"type":"user","message":{"role":"user","content":"Follow up."}}));
    let resumed = stream.until("result");
    assert_eq!(resumed["is_error"], false, "{resumed}");
    let followed_up = stream.until("result");
    assert_eq!(followed_up["is_error"], false, "{followed_up}");
    stream.finish();

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(requests[0]["model"], "claude-opus-4-6");
    assert_eq!(requests[0]["output_config"]["effort"], "low");
    assert!(requests[0]["messages"].to_string().contains(prompt));
    assert!(
        requests[0]["messages"]
            .to_string()
            .contains("Background fixture finished.")
    );
    assert_eq!(requests[1]["model"], "claude-sonnet-5-5");
    assert_eq!(requests[1]["output_config"]["effort"], "medium");
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.model, "claude-sonnet-5-5");
    assert_eq!(saved.context.turn_model, None);
    assert!(std::fs::read(path).unwrap().starts_with(&saved_prefix));
}

#[test]
fn sdk_required_verification_keeps_the_slash_skill_model_through_its_reply() {
    let workspace = Workspace::with_noa_check("#!/bin/sh\nprintf verified-fixture\n");
    let skill = workspace.path(".claude/skills/verify-fixture");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Check a fixture\nmodel: claude-opus-4-6\neffort: xhigh\n---\nReview the fixture.\n",
    )
    .unwrap();
    let server = FakeAnthropic::answering(&[
        "Initial answer.",
        "Verified initial answer.",
        "Follow-up answer.",
        "Verified follow-up answer.",
    ]);
    let path = workspace.path("verified-skill.jsonl");
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--permissions",
            "full",
            "--allowedTools=Bash,verify",
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "medium",
            "--session",
            path.to_str().unwrap(),
        ],
    );
    for (prompt, model, effort) in [
        ("/verify-fixture", Some("claude-opus-4-6"), Some("xhigh")),
        ("Follow up.", None, None),
    ] {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        let result = stream.until("result");
        assert_eq!(result["is_error"], false, "{result}");
        let saved = noa_code_agent::Session::read(&path).unwrap();
        assert_eq!(saved.config.model, "claude-sonnet-5-5");
        assert_eq!(saved.context.turn_model.as_deref(), model);
        assert_eq!(saved.context.turn_effort.as_deref(), effort);
    }
    stream.finish();
    let requests = server.requests();
    assert_eq!(requests.len(), 4, "{requests:?}");
    for (request, (model, effort)) in requests.iter().zip([
        ("claude-opus-4-6", "high"),
        ("claude-opus-4-6", "high"),
        ("claude-sonnet-5-5", "medium"),
        ("claude-sonnet-5-5", "medium"),
    ]) {
        assert_eq!(request["model"], model, "{request}");
        assert_eq!(request["output_config"]["effort"], effort, "{request}");
    }
    for index in [1, 3] {
        let messages = requests[index]["messages"].as_array().unwrap();
        let feedback = messages.last().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        let (_, result) = feedback.split_once("\n\n").unwrap();
        let result: Value = serde_json::from_str(result).unwrap();
        assert_eq!(result["is_error"], false, "{feedback}");
        assert!(
            result["output"]
                .as_str()
                .unwrap()
                .contains("verified-fixture"),
            "{feedback}"
        );
    }
}

#[test]
fn sdk_model_skill_effort_applies_to_later_requests_in_the_same_turn() {
    use noa_code_agent::Session;

    let workspace = Workspace::new();
    for (name, content) in [
        (
            "broken-fixture",
            "---\ndescription: Failing fixture\neffort: max\n---\n!`exit 7`\n",
        ),
        (
            "check-fixture",
            concat!(
                "---\ndescription: Check a fixture\neffort: xhigh\nallowed-tools: Bash(printf *)\n---\n",
                "Instructions for the fixture at ${CLAUDE_EFFORT}.\n",
                "!`printf 'sdk-shell-effort=%s' '${CLAUDE_EFFORT}'`\n",
            ),
        ),
    ] {
        let folder = workspace.path(".claude/skills").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("SKILL.md"), content).unwrap();
    }
    let server = FakeAnthropic::serving(vec![
        tool_batch([("broken", "Skill", json!({"skill":"broken-fixture"}))]),
        tool_batch([("checked", "Skill", json!({"skill":"check-fixture"}))]),
        reply("Checked", "end_turn"),
        reply("Followed up", "end_turn"),
    ]);
    let path = workspace.path("session.jsonl");
    let mut stream = PrintStream::start_with(
        &workspace,
        &server,
        &[
            "--model",
            "claude-sonnet-5-5",
            "--effort",
            "medium",
            "--allowedTools=Skill",
            "--session",
            path.to_str().unwrap(),
        ],
    );
    for (prompt, recorded) in [
        ("Use the fixture skills", Some("xhigh")),
        ("Follow up", None),
    ] {
        stream.send(json!({"type":"user","message":{"role":"user","content":prompt}}));
        let event = stream.until("result");
        assert_eq!(event["is_error"], false, "{event}");
        let saved = Session::read(&path).unwrap();
        assert_eq!(saved.config.effort, "medium");
        assert_eq!(saved.context.turn_effort.as_deref(), recorded);
    }
    stream.finish();
    let requests = server.requests();
    assert_eq!(requests.len(), 4, "{requests:?}");
    for (request, expected) in requests.iter().zip(["medium", "medium", "xhigh", "medium"]) {
        assert_eq!(request["output_config"]["effort"], expected, "{request}");
    }
    let failed = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .find(|block| block["tool_use_id"] == "broken")
        .unwrap();
    assert_eq!(failed["is_error"], true, "{failed}");
    let messages = requests[2]["messages"].to_string();
    assert!(
        messages.contains("Instructions for the fixture at xhigh."),
        "{messages}"
    );
    assert!(messages.contains("sdk-shell-effort=xhigh"), "{messages}");
}
