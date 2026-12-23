use super::super::verification::{VERIFY_EVIDENCE, VERIFY_INSTRUCTIONS};
use super::*;

#[tokio::test]
async fn required_verification_preserves_the_turn_selection_in_the_saved_session() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let agent = Agent {
        client: Box::new(DisplayFixture {
            recorded: cwd.join("unused"),
            interactive: false,
        }),
        fallback: None,
        tools: Vec::new(),
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: noa_code_core::ToolContext { cwd: cwd.clone() },
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: retry(),
    };
    let verify = noa_code_tools::Verify::new(
        noa_code_tools::VerificationPlan {
            command: "printf verification-passed".into(),
            full: "printf verification-passed".into(),
            environment: Vec::new(),
            needs_unsandboxed: Vec::new(),
        },
        noa_code_tools::PermissionMode::Full,
        |_| false,
        noa_code_tools::ProtectedPaths::default(),
    );
    let cfg = noa_code_agent::SessionConfig {
        cwd: cwd.clone(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "full".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let path = cwd.join("verification-turn.jsonl");
    let mut journal = noa_code_agent::Session::create(&path, cfg.clone())
        .unwrap()
        .into_journal();
    journal.set_next_task_with_model(
        Some(TaskInput {
            text: "/verify-fixture".into(),
            findings: None,
            handoff: None,
            checkpoint: None,
            message_uuid: None,
            turn_effort: Some("xhigh".into()),
            invoked_skills: Vec::new(),
        }),
        Some("claude-opus-4-6".into()),
    );
    let mut terminal = Terminal::new(false, false, true, None);
    let mut turn = agent.turn();
    let initial = turn
        .run_from_blocks(
            Some(vec![Block::Text("Check the fixture.".into())]),
            Vec::new(),
            None,
            &mut terminal,
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(initial.stop, StopReason::EndTurn);
    journal.working_model_recorder()(&cfg.model, &cfg.effort, Some("low")).unwrap();
    let saved_prefix = std::fs::read(&path).unwrap();
    let result = verify_completion(&mut turn, &verify, Ok(initial), &mut terminal, &mut journal)
        .await
        .unwrap();
    assert_eq!(result.stop, StopReason::EndTurn);
    let feedback = noa_code_agent::response_text(&result.messages[2].blocks);
    assert!(feedback.starts_with(VERIFICATION_FEEDBACK), "{feedback}");
    assert!(feedback.contains("verification-passed"), "{feedback}");
    assert_eq!(journal.turn_model(), Some("claude-opus-4-6"));
    assert_eq!(journal.turn_effort().as_deref(), Some("low"));
    drop(journal);
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.config.model, cfg.model);
    assert_eq!(saved.config.effort, cfg.effort);
    assert_eq!(saved.context.turn_model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(saved.context.turn_effort.as_deref(), Some("low"));
    assert_eq!(saved.messages, result.messages);
    let current = std::fs::read_to_string(&path).unwrap();
    assert!(current.as_bytes().starts_with(&saved_prefix));
    let mut legacy = String::new();
    let mut removed_marker = false;
    for line in current.lines() {
        let mut row: Value = serde_json::from_str(line).unwrap();
        removed_marker |= row
            .as_object_mut()
            .unwrap()
            .remove("turn_context")
            .is_some();
        legacy.push_str(&row.to_string());
        legacy.push('\n');
    }
    assert!(removed_marker);
    std::fs::write(&path, legacy).unwrap();
    let restored = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(
        restored.context.turn_model.as_deref(),
        Some("claude-opus-4-6")
    );
    assert_eq!(restored.context.turn_effort.as_deref(), Some("low"));
    assert_eq!(restored.messages, result.messages);
}

#[test]
fn changing_tools_on_resume_drops_stale_manual_verification_instructions() {
    let mut prompt = "Project instructions".to_owned();
    configure_verification_prompt(&mut prompt, true, true);
    assert!(prompt.contains(VERIFY_INSTRUCTIONS));
    assert!(prompt.ends_with(VERIFY_EVIDENCE));

    configure_verification_prompt(&mut prompt, true, false);
    assert_eq!(prompt, format!("Project instructions{VERIFY_EVIDENCE}"));

    configure_verification_prompt(&mut prompt, false, false);
    assert_eq!(prompt, "Project instructions");
}
