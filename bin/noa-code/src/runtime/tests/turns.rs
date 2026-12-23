use super::*;

#[tokio::test]
async fn message_display_batches_keep_the_journal_and_next_model_request_original() {
    for interactive in [false, true] {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let recorded = cwd.join("display-batches.jsonl");
        let hooks = crate::sdk_hooks::configured_tool_hooks(
            cwd,
            json!({
                "hooks":{"MessageDisplay":[{"matcher":"ignored","hooks":[
                    {"type":"command","command": concat!(
                        "cat >> display-batches.jsonl; ",
                        "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"MessageDisplay\",",
                        "\"displayContent\":\"[display]\"},\"continue\":false,\"systemMessage\":\"hidden\"}'"
                    )},
                    {"type":"command","command": concat!(
                        "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"MessageDisplay\",",
                        "\"displayContent\":\"invalid replacement\"}}'; exit 2"
                    )}
                ]}]}
            }),
        );
        let base = noa_code_tools::PermissionMode::Full;
        let runtime = Runtime {
            forks: Default::default(),
            agent: Agent {
                client: Box::new(DisplayFixture {
                    recorded: recorded.clone(),
                    interactive,
                }),
                fallback: None,
                tools: Vec::new(),
                system: String::new(),
                system_update: Arc::default(),
                file_instructions: None,
                cx: noa_code_core::ToolContext { cwd: cwd.into() },
                additional_directories: Vec::new(),
                max_turns: 2,
                retry: retry(),
            },
            skill_runner: None,
            verification: None,
            reviewer: None,
            review_allowed: false,
            patterns: Vec::new(),
            permissions: crate::permission_controls::Controls::new(
                Arc::default(),
                base,
                "default",
                false,
                (false, false),
                Arc::default(),
                Vec::new(),
            ),
            checkpoints: None,
            workflows: Default::default(),
            code_mode: crate::code_mode::CodeModeState::Off,
        };
        let mut terminal = Terminal::new(false, false, !interactive, None);
        terminal.tool_hooks = Some(hooks);
        let mut state = crate::sessions::ConversationState::new(None);
        let turn = runtime
            .run_turn(
                Some(&tui::Task::new("Show two lines".into())),
                None,
                state.history.clone(),
                &mut terminal,
                &mut state.journal,
            )
            .await
            .unwrap();
        let mut outcome = state.finish(turn, false).unwrap();
        assert_eq!(outcome.stop, StopReason::EndTurn);
        assert_eq!(state.report.as_deref(), Some("first\nsecond\n"));
        assert!(!terminal.display_report(&mut outcome));
        assert_eq!(
            outcome.final_text,
            if interactive {
                "first\nsecond\n"
            } else {
                "[display]"
            }
        );
        let transcript = cwd.join("display-session.jsonl");
        state
            .save(
                &transcript,
                &noa_code_agent::SessionConfig {
                    cwd: cwd.into(),
                    provider: "anthropic".into(),
                    model: "fixture".into(),
                    effort: "medium".into(),
                    permissions: "default".into(),
                    compaction: false,
                    system: String::new(),
                    agent: None,
                },
            )
            .unwrap();
        let saved = std::fs::read_to_string(transcript).unwrap();
        assert!(saved.contains("first\\nsecond\\n"), "{saved}");
        assert!(!saved.contains("[display]"), "{saved}");

        let turn = runtime
            .run_turn(
                Some(&tui::Task::new("What did you say?".into())),
                None,
                state.history.clone(),
                &mut terminal,
                &mut state.journal,
            )
            .await
            .unwrap();
        assert_eq!(state.finish(turn, false).unwrap().final_text, "");
        let batches: Vec<Value> = std::fs::read_to_string(recorded)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let expected = if interactive {
            vec![("first\n", false), ("second\n", false), ("", true)]
        } else {
            vec![("first\nsecond\n", true)]
        };
        assert_eq!(batches.len(), expected.len());
        for (index, (batch, (delta, final_batch))) in batches.iter().zip(expected).enumerate() {
            assert_eq!(batch["hook_event_name"], "MessageDisplay");
            assert_eq!(batch["delta"], delta);
            assert_eq!(batch["index"], index);
            assert_eq!(batch["final"], final_batch);
            assert_eq!(batch["message_id"], batches[0]["message_id"]);
            assert_eq!(batch["turn_id"], batches[0]["turn_id"]);
            assert!(batch.get("permission_mode").is_none());
        }
        assert_ne!(batches[0]["message_id"], batches[0]["turn_id"]);
    }
}

#[tokio::test]
async fn read_image_reaches_the_model_in_the_next_turn() {
    let dir = noa_code_tools::tempdir().unwrap();
    let cwd = dir.path().canonicalize().unwrap();
    let bytes = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x00\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
    std::fs::write(cwd.join("fixture.gif"), bytes).unwrap();
    let agent = Agent {
        client: Box::new(FileToolClient),
        fallback: None,
        tools: vec![Box::new(noa_code_tools::Read::default())],
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: noa_code_core::ToolContext { cwd },
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: retry(),
    };
    let mut terminal = Terminal::new(false, false, true, None);
    let outcome = agent.run("read-image", &mut terminal).await.unwrap();
    assert_eq!(outcome.final_text, noa_code_core::encode_base64(bytes));
    assert!(matches!(outcome.messages[2].blocks.as_slice(),
        [Block::ToolResult { call_id, parts, is_error: false, .. }]
        if call_id == "file-1" && matches!(parts.as_slice(), [ToolResultPart::Image(image)] if image.media_type() == "image/gif")));
}

#[tokio::test]
async fn slash_skill_grants_apply_to_model_calls_and_clear_at_the_next_user_prompt() {
    struct ShellClient;

    #[noa_code_core::async_trait]
    impl ModelClient for ShellClient {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, ModelError> {
            let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
                [Block::Text(prompt)] => {
                    let skill_active = prompt.contains("Check the fixture.");
                    assert_eq!(
                        request.tools.iter().any(|tool| tool.name == "grep"),
                        !skill_active,
                        "prompt {prompt:?}, tools {:?}",
                        request
                            .tools
                            .iter()
                            .map(|tool| &tool.name)
                            .collect::<Vec<_>>(),
                    );
                    (
                        vec![Block::ToolCall {
                            id: format!("bash-{}", request.messages.len()),
                            name: "bash".into(),
                            input: serde_json::json!({"command":"printf skill-permission-fixture"}),
                        }],
                        StopReason::ToolUse,
                    )
                }
                [Block::ToolResult { content, .. }] => {
                    (vec![Block::Text(content.clone())], StopReason::EndTurn)
                }
                blocks => panic!("unexpected fixture input: {blocks:?}"),
            };
            Ok(noa_code_core::Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let folder = noa_code_tools::tempdir().unwrap();
    let cwd = folder.path().canonicalize().unwrap();
    let skill = cwd.join(".claude/skills/fixture");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nallowed-tools: Bash(printf skill-permission-fixture)\ndisallowed-tools: Grep\n---\nCheck the fixture.",
    )
    .unwrap();
    let rules = Arc::new(noa_code_tools::PermissionRules::default());
    rules
        .set_mode(Some(noa_code_tools::ClaudePermissionMode::Manual))
        .unwrap();
    let skills = noa_code_tools::ContextFiles::with_permission_rules(
        &cwd,
        &[],
        Some("skills"),
        None,
        rules.clone(),
    );
    let base = noa_code_tools::PermissionMode::Full;
    let tools = noa_code_tools::session_tools_with_file_feedback(
        base,
        |_| false,
        Default::default(),
        rules.clone(),
        None,
        None,
    )
    .0
    .into_iter()
    .map(crate::tool_selection::with_skill_availability)
    .collect();
    let runtime = Runtime {
        forks: Default::default(),
        agent: Agent {
            client: Box::new(ShellClient),
            fallback: None,
            tools,
            system: String::new(),
            system_update: Arc::default(),
            file_instructions: None,
            cx: noa_code_core::ToolContext { cwd },
            additional_directories: Vec::new(),
            max_turns: 2,
            retry: retry(),
        },
        skill_runner: None,
        verification: None,
        reviewer: None,
        review_allowed: false,
        patterns: Vec::new(),
        permissions: crate::permission_controls::Controls::new(
            rules,
            base,
            "default",
            false,
            (false, false),
            Arc::default(),
            Vec::new(),
        ),
        checkpoints: None,
        workflows: Default::default(),
        code_mode: crate::code_mode::CodeModeState::Off,
    };
    let mut terminal = Terminal::new(false, false, true, None);
    let mut state = crate::sessions::ConversationState::new(None);
    for (prompt, expected) in [
        ("/fixture", "exit: 0\nskill-permission-fixture"),
        (
            "Repeat the check.",
            "permission required by Claude Code settings",
        ),
    ] {
        let mut task = tui::Task::new(prompt.into());
        task.apply_project_skill(&skills).unwrap();
        let turn = Box::pin(runtime.run_turn(
            Some(&task),
            None,
            state.history.clone(),
            &mut terminal,
            &mut state.journal,
        ))
        .await
        .unwrap();
        let answer = state.finish(turn, false).unwrap().final_text;
        assert!(answer.contains(expected), "{answer}");
    }
}

#[tokio::test]
async fn doctor_prompt_audit_sends_the_requested_scope_with_read_only_tools() {
    struct AuditClient;

    #[noa_code_core::async_trait]
    impl ModelClient for AuditClient {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, ModelError> {
            let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
                [Block::Text(text)]
                    if text
                        .lines()
                        .any(|line| line.starts_with("/checkup prompt-audit ")) =>
                {
                    assert!(text.contains("docs/My Guide.md"));
                    assert!(text.contains(crate::doctor::AUDIT_PROMPT));
                    assert_eq!(
                        request
                            .tools
                            .iter()
                            .map(|tool| tool.name.as_str())
                            .collect::<Vec<_>>(),
                        ["read", "grep", "glob"]
                    );
                    (
                        vec![
                            Block::ToolCall {
                                id: "read-guide".into(),
                                name: "read".into(),
                                input: serde_json::json!({"path":"docs/My Guide.md"}),
                            },
                            Block::ToolCall {
                                id: "unexpected-command".into(),
                                name: "bash".into(),
                                input: serde_json::json!({"command":"touch audit-marker"}),
                            },
                        ],
                        StopReason::ToolUse,
                    )
                }
                [
                    Block::ToolResult {
                        content,
                        is_error: false,
                        ..
                    },
                    Block::ToolResult { is_error: true, .. },
                ] => {
                    assert!(content.contains("Outdated instruction."), "{content}");
                    (
                        vec![Block::Text("Review the old instruction.".into())],
                        StopReason::EndTurn,
                    )
                }
                [Block::Text(text)] if text.lines().any(|line| line == "Continue normally.") => {
                    assert!(request.tools.iter().any(|tool| tool.name == "bash"));
                    (
                        vec![Block::Text("Continuing normally.".into())],
                        StopReason::EndTurn,
                    )
                }
                blocks => panic!("unexpected request: {blocks:?}"),
            };
            Ok(noa_code_core::Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join("docs")).unwrap();
    std::fs::write(cwd.join("docs/My Guide.md"), "Outdated instruction.").unwrap();
    let base = noa_code_tools::PermissionMode::Full;
    let rules = Arc::new(noa_code_tools::PermissionRules::default());
    let tools = noa_code_tools::session_tools_with_file_feedback(
        base,
        |_| true,
        Default::default(),
        rules.clone(),
        None,
        None,
    )
    .0
    .into_iter()
    .map(crate::tool_selection::with_skill_availability)
    .collect();
    let runtime = Runtime {
        forks: Default::default(),
        agent: Agent {
            client: Box::new(AuditClient),
            fallback: None,
            tools,
            system: String::new(),
            system_update: Arc::default(),
            file_instructions: None,
            cx: noa_code_core::ToolContext { cwd: cwd.clone() },
            additional_directories: vec![],
            max_turns: 2,
            retry: retry(),
        },
        skill_runner: None,
        verification: None,
        reviewer: None,
        review_allowed: false,
        patterns: vec![],
        permissions: crate::permission_controls::Controls::new(
            rules,
            base,
            "full",
            false,
            (false, false),
            Arc::default(),
            vec![],
        ),
        checkpoints: None,
        workflows: Default::default(),
        code_mode: crate::code_mode::CodeModeState::Off,
    };
    let mut terminal = Terminal::new(false, false, true, None);
    let mut state = crate::sessions::ConversationState::new(None);
    for (prompt, expected) in [
        (
            "/checkup prompt-audit docs/My Guide.md",
            "Review the old instruction.",
        ),
        ("Continue normally.", "Continuing normally."),
    ] {
        let mut task = tui::Task::from_user(prompt.into());
        task.expand_builtin_prompt(&crate::settings::Settings::default(), None)
            .unwrap();
        let turn = Box::pin(runtime.run_turn(
            Some(&task),
            None,
            state.history.clone(),
            &mut terminal,
            &mut state.journal,
        ))
        .await
        .unwrap();
        assert_eq!(state.finish(turn, false).unwrap().final_text, expected);
    }
    assert!(!cwd.join("audit-marker").exists());
}
