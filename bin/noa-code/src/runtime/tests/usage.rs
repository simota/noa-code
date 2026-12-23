use super::*;

#[tokio::test]
async fn scheduled_usage_follows_turn_boundaries_and_excludes_failed_preparation() {
    struct MeteredModel;

    #[noa_code_core::async_trait]
    impl ModelClient for MeteredModel {
        async fn send(
            &self,
            _: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, ModelError> {
            Ok(noa_code_core::Response {
                blocks: vec![Block::Text("Done.".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: Some(20),
            })
        }
    }

    let workspace = noa_code_tools::tempdir().unwrap();
    let mut runtime = Runtime {
        agent: Agent {
            client: Box::new(MeteredModel),
            fallback: None,
            tools: Vec::new(),
            system: String::new(),
            system_update: Default::default(),
            file_instructions: None,
            cx: noa_code_core::ToolContext {
                cwd: workspace.path().to_owned(),
            },
            additional_directories: Vec::new(),
            max_turns: 3,
            retry: retry(),
        },
        forks: Default::default(),
        skill_runner: None,
        verification: None,
        reviewer: None,
        review_allowed: false,
        patterns: Vec::new(),
        permissions: crate::permission_controls::Controls::new(
            Arc::default(),
            noa_code_tools::PermissionMode::Full,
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
    terminal.slash_commands = true;
    terminal
        .background
        .schedules()
        .configure(true, true, false, Vec::new());
    let mut state = crate::sessions::ConversationState::new(None);
    for input in ["/loop Review CI", "Summarize the session"] {
        let turn = runtime
            .run_turn(
                Some(&tui::Task::new(input.into())),
                None,
                state.history.clone(),
                &mut terminal,
                &mut state.journal,
            )
            .await
            .unwrap();
        assert_eq!(state.finish(turn, false).unwrap().stop, StopReason::EndTurn);
    }
    let runs = &state.journal.context().scheduled_runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].prompt, "Review CI");
    let usage = state.journal.recorded_usage();
    let attribution = usage
        .iter()
        .map(|entry| {
            entry
                .activity
                .as_ref()
                .unwrap()
                .extensions
                .as_ref()
                .unwrap()
                .scheduled_run
                .as_deref()
        })
        .collect::<Vec<_>>();
    assert_eq!(attribution, [Some(runs[0].id.as_ref()), None]);

    runtime.reviewer = Some(Box::new(MeteredModel));
    let failed = runtime
        .run_turn(
            Some(&tui::Task::new("/loop Prepare a new task".into())),
            None,
            state.history.clone(),
            &mut terminal,
            &mut state.journal,
        )
        .await;
    assert!(matches!(failed, Err(ModelError::Protocol(_))));
    assert_eq!(state.journal.context().scheduled_runs.len(), 1);
}

#[test]
fn attributes_successful_skills_to_the_active_turn_and_their_plugin_owner() {
    use noa_code_core::Role;
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let plugin = cwd.join("toolbox");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("skills/lint")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"toolbox"}"#,
    )
    .unwrap();
    std::fs::write(plugin.join("skills/lint/SKILL.md"), "Check the fixture.").unwrap();
    let rules = Arc::new(noa_code_tools::PermissionRules::default());
    let (plugins, errors) =
        noa_code_tools::LocalPlugin::discover(&[plugin], &rules, |_, enabled| enabled);
    assert!(errors.is_empty(), "{errors:?}");
    let catalog = noa_code_tools::ContextFiles::with_permission_rules(&cwd, &[], None, None, rules)
        .with_plugins(plugins.into());
    assert_eq!(
        catalog.skill_plugin("toolbox:lint").as_deref(),
        Some("toolbox")
    );

    let message = |role, text: &str| Message {
        role,
        blocks: vec![Block::Text(text.into())],
    };
    let skill_call = |id: &str, name: &str| Block::ToolCall {
        id: id.into(),
        name: "Skill".into(),
        input: json!({"skill": name}),
    };
    let mut messages = vec![
        message(
            Role::User,
            "Earlier task\n\n<selected_skill name=\"older\">\nOlder instructions\n</selected_skill>",
        ),
        message(Role::Assistant, "Earlier task done."),
        message(
            Role::User,
            "New task\n\n<selected_skill name=\"toolbox:lint\">\nActive instructions\n</selected_skill>",
        ),
        Message {
            role: Role::Assistant,
            blocks: vec![
                skill_call("passed", "summarize"),
                skill_call("denied", "blocked"),
            ],
        },
        Message {
            role: Role::User,
            blocks: vec![
                ToolOutput::ok("instructions").into_block("passed".into()),
                ToolOutput::rejected("Denied").into_block("denied".into()),
            ],
        },
    ];
    let report = |messages: &[Message], subagent| {
        usage_extensions(
            &Request {
                system: "",
                tools: &[],
                messages,
            },
            &Default::default(),
            Some(&catalog),
            None,
            (subagent, &[]),
        )
    };
    let usage = report(&messages, Some("reviewer"));
    assert_eq!(
        usage.skills,
        ["summarize".to_owned(), "toolbox:lint".to_owned()].into()
    );
    assert_eq!(usage.plugins, ["toolbox".to_owned()].into());
    assert_eq!(usage.subagent.as_deref(), Some("reviewer"));

    messages.extend([
        message(Role::Assistant, "Done."),
        message(Role::User, "Unrelated task"),
    ]);
    assert_eq!(
        report(&messages, None),
        noa_code_agent::RequestExtensions::default()
    );
}

#[tokio::test]
async fn web_search_is_capped_per_sdk_turn_and_across_interactive_turns() {
    struct SearchClient;

    #[noa_code_core::async_trait]
    impl ModelClient for SearchClient {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, ModelError> {
            let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
                [Block::Text(_)] => (
                    vec![Block::ToolCall {
                        id: format!("search-{}", request.messages.len()),
                        name: "WebSearch".into(),
                        input: json!({"query":"Search fixture"}),
                    }],
                    StopReason::ToolUse,
                ),
                [Block::ToolResult { content, .. }] => {
                    (vec![Block::Text(content.clone())], StopReason::EndTurn)
                }
                blocks => panic!("unexpected search fixture input: {blocks:?}"),
            };
            Ok(noa_code_core::Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let dir = noa_code_tools::tempdir().unwrap();
    for (interactive, second_result) in [
        (false, "cannot build request"),
        (true, "The WebSearch limit was reached"),
    ] {
        let limit = crate::web_tools::SearchLimit::new(interactive, Some(1), Some(0));
        let rules = Arc::new(noa_code_tools::PermissionRules::default());
        let runtime = Runtime {
            forks: Default::default(),
            agent: Agent {
                client: Box::new(SearchClient),
                fallback: None,
                tools: vec![Box::new(crate::web_tools::Web {
                    kind: noa_code_tools::WebTool::Search,
                    client: crate::web_tools::WebClient::Session(Arc::new(
                        noa_code_anthropic::AnthropicClient::new(
                            "fixture".into(),
                            "invalid URL".into(),
                        ),
                    )),
                    rules: rules.clone(),
                    approve: |_| true,
                    search_limit: limit.clone(),
                    background: Default::default(),
                })],
                system: String::new(),
                system_update: Arc::default(),
                file_instructions: None,
                cx: noa_code_core::ToolContext {
                    cwd: dir.path().into(),
                },
                additional_directories: Vec::new(),
                max_turns: 3,
                retry: retry(),
            },
            skill_runner: None,
            verification: None,
            reviewer: None,
            review_allowed: false,
            patterns: Vec::new(),
            permissions: crate::permission_controls::Controls::new(
                rules,
                noa_code_tools::PermissionMode::Full,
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
        terminal.web_search_limit = Some(limit);
        let mut state = crate::sessions::ConversationState::new(None);
        for (prompt, expected) in [
            ("First query", "cannot build request"),
            ("Second query", second_result),
        ] {
            let turn = runtime
                .run_turn(
                    Some(&tui::Task::new(prompt.into())),
                    None,
                    state.history.clone(),
                    &mut terminal,
                    &mut state.journal,
                )
                .await
                .unwrap();
            let answer = state.finish(turn, false).unwrap().final_text;
            assert!(answer.contains(expected), "{answer}");
        }
    }
}
