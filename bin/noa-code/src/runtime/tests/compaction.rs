use super::*;

#[tokio::test]
async fn automatic_compaction_reloads_skill_descriptions_and_dispatches_new_skills() {
    use noa_code_core::{LocalCompaction, Provider, Response, Role, ToolContext};

    #[derive(Clone)]
    struct CompactingModel {
        cwd: std::path::PathBuf,
        native: bool,
        summarize: bool,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for CompactingModel {
        fn requires_local_compaction(&self) -> bool {
            !self.native
        }

        fn client_for_local_compaction(&self) -> Option<LocalCompaction> {
            (!self.native).then(|| LocalCompaction {
                trigger: Some(1_800),
                client: Box::new(Self {
                    summarize: true,
                    ..self.clone()
                }),
            })
        }

        async fn count_input_tokens(
            &self,
            request: &Request<'_>,
        ) -> Result<Option<u64>, ModelError> {
            Ok(Some(if request.messages.len() == 1 {
                800
            } else {
                2_500
            }))
        }

        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            let compact = self.native
                && !request
                    .messages
                    .iter()
                    .any(noa_code_agent::has_compaction_summary);
            let (block, stop) = if self.summarize || compact {
                let spec = request.tools.iter().find(|tool| tool.name == "Skill");
                if self.native {
                    let description = &spec.unwrap().description;
                    assert!(description.contains("Old description."));
                    assert!(description.contains("Deleted skill."));
                    std::fs::remove_file(self.cwd.join(".claude/skills/deleted/SKILL.md")).unwrap();
                } else {
                    assert!(spec.is_none());
                }
                std::fs::write(
                    self.cwd.join(".claude/skills/fresh/SKILL.md"),
                    "---\ndescription: Updated description.\n---\nNewly loaded skill body.",
                )
                .unwrap();
                if self.summarize {
                    (
                        Block::Text("Earlier work summarized.".into()),
                        StopReason::EndTurn,
                    )
                } else {
                    (
                        Block::Opaque {
                            provider: Provider::Anthropic,
                            raw: json!({"type":"compaction","content":"Earlier work summarized."}),
                        },
                        StopReason::Continue,
                    )
                }
            } else if let Some(Block::ToolResult {
                content, is_error, ..
            }) = request
                .messages
                .last()
                .and_then(|message| message.blocks.last())
            {
                assert!(!is_error, "{content}");
                (Block::Text(content.clone()), StopReason::EndTurn)
            } else {
                let skill = request
                    .tools
                    .iter()
                    .find(|tool| tool.name == "Skill")
                    .unwrap();
                assert!(
                    skill.description.contains("Updated description."),
                    "{skill:?}"
                );
                assert!(!skill.description.contains("Old description."), "{skill:?}");
                assert!(!skill.description.contains("Deleted skill."), "{skill:?}");
                (
                    Block::ToolCall {
                        id: "fresh-skill".into(),
                        name: "Skill".into(),
                        input: json!({"skill":"fresh"}),
                    },
                    StopReason::ToolUse,
                )
            };
            Ok(Response {
                blocks: vec![block],
                stop,
                cached_input_tokens: None,
            })
        }
    }

    for native in [false, true] {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let skills = cwd.join(".claude/skills");
        std::fs::create_dir_all(skills.join("fresh")).unwrap();
        if native {
            std::fs::write(
                skills.join("fresh/SKILL.md"),
                "---\ndescription: Old description.\n---\nOld body.",
            )
            .unwrap();
            std::fs::create_dir_all(skills.join("deleted")).unwrap();
            std::fs::write(
                skills.join("deleted/SKILL.md"),
                "---\ndescription: Deleted skill.\n---\nOld body.",
            )
            .unwrap();
        }
        let files = noa_code_tools::ContextFiles::new(&cwd, &[], "skills");
        let agent = Agent {
            client: Box::new(CompactingModel {
                cwd: cwd.clone(),
                native,
                summarize: false,
            }),
            fallback: None,
            tools: vec![crate::tool_selection::with_skill_availability(
                files.skill_tool(),
            )],
            system: String::new(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext { cwd },
            additional_directories: Vec::new(),
            max_turns: 8,
            retry: retry(),
        };
        let history = vec![
            Message {
                role: Role::User,
                blocks: vec![Block::Text("Earlier task.".into())],
            },
            Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("Earlier reply.".into())],
            },
        ];
        let mut terminal = Terminal::new(false, false, true, None);
        terminal.usage_skills = Some(Box::new(files));
        let outcome = agent
            .run_from(
                Some("Continue."),
                history,
                Some(StopReason::EndTurn),
                &mut terminal,
                None,
            )
            .await
            .unwrap();
        assert_eq!(outcome.final_text, "Newly loaded skill body.");
    }
}

#[tokio::test]
async fn manual_compaction_preserves_skill_config_change_approval() {
    for protected in [false, true] {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap();
        let directory = cwd.join(".claude/skills/check");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("SKILL.md");
        std::fs::write(&path, "---\ndescription: Original description.\n---\nBody.").unwrap();
        let files = noa_code_tools::ContextFiles::new(&cwd, &[], "skills");
        files.watch_skill_reloads(protected);
        std::fs::write(&path, "---\ndescription: Updated description.\n---\nBody.").unwrap();
        let mut terminal = Terminal::new(false, false, true, None);
        terminal.usage_skills = Some(Box::new(files.clone()));
        terminal
            .after_compaction(CompactTrigger::Manual, "Summary.", None, None)
            .await;
        let expected = if protected {
            "Original description."
        } else {
            "Updated description."
        };
        assert!(files.skill_tool().spec().description.contains(expected));
    }
}

#[tokio::test]
async fn compaction_rereads_instructions_and_notifies_hooks_with_the_new_files() {
    use crate::sdk_hooks::EndReason;
    use crate::settings::{InstructionSettings, Settings};
    use noa_code_agent::{InstructionSources, Session, SessionConfig};
    use serde_json::json;

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let sources = InstructionSources {
        project: true,
        ..InstructionSources::default()
    };
    let document = cwd.join("CLAUDE.md");
    std::fs::write(&document, "Previous guide.").unwrap();
    let settings = json!({"autoMemoryEnabled":false,"hooks":{"InstructionsLoaded":[{"matcher":"^compact$","hooks":[
        {"type":"command","command":"cat >> compact-observations.jsonl"}
    ]}]}});
    let mut settings = Settings::load_with_managed(
        &cwd,
        None,
        sources,
        Some(("fixture".into(), settings.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    settings
        .directories
        .start_session(
            Some(&cwd.join("conversation.jsonl")),
            Some("fixture-session"),
            false,
            true,
        )
        .unwrap();
    let loader = InstructionSettings::new(&cwd, None, &settings, sources, true, None).unwrap();
    let startup = loader.primary().unwrap();
    let original = format!("prefix{startup}suffix");
    let path = cwd.join("conversation.jsonl");
    let mut journal = Session::create(
        &path,
        SessionConfig {
            cwd: cwd.clone(),
            provider: "anthropic".into(),
            model: "fixture".into(),
            effort: "high".into(),
            permissions: "default".into(),
            compaction: true,
            system: original.clone(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    settings
        .directories
        .configure_instructions(loader, "prefix".len().."prefix".len() + startup.len(), &[])
        .unwrap();
    settings.directories.configure_prompt(
        Arc::new(crate::PromptOptions {
            replacement: (Some("New prefix".into()), None),
            appendix: (Some("New appendix".into()), None),
            default: "Default".into(),
            snapshot: true,
            exclude_dynamic_sections: false,
        }),
        &original,
    );
    assert!(
        settings
            .directories
            .effective_system(&original)
            .contains("Previous guide.")
    );
    assert!(!cwd.join("compact-observations.jsonl").exists());
    std::fs::write(&document, "Reloaded guide. @new-rule.md").unwrap();
    let import = cwd.join("new-rule.md");
    std::fs::write(&import, "Newly imported during compaction.").unwrap();

    let mut terminal = Terminal::new(false, false, true, None);
    terminal.compaction_hooks = Some(CompactionHooks {
        sdk: None,
        directories: settings.directories.clone(),
        cwd: cwd.clone(),
        files: noa_code_tools::ContextFiles::new(&cwd, &[], ".claude/skills"),
        input: settings.directories.start_input(&cwd),
        prompt_id: None,
    });
    terminal
        .after_compaction(
            CompactTrigger::Manual,
            "Fixture summary",
            None,
            Some(&mut journal),
        )
        .await;
    let current = settings.directories.effective_system(&original);
    assert!(current.starts_with("New prefix") && current.ends_with("\n\nNew appendix"));
    assert!(!current.contains("Previous guide."));
    assert!(current.contains("Reloaded guide."));
    assert!(current.contains("Newly imported during compaction."));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.system, current);
    assert_eq!(Session::inspect(&path).unwrap().system, current);
    assert_eq!(
        saved.context.instruction_range,
        Some("New prefix".len()..current.len() - "\n\nNew appendix".len())
    );
    std::fs::write(&document, [0xff]).unwrap();
    terminal
        .after_auto_compaction_with_log("Second summary", None, Some(&mut journal))
        .await;
    assert_eq!(settings.directories.effective_system(&original), current);
    assert_eq!(Session::read(&path).unwrap().config.system, current);
    std::fs::remove_file(&document).unwrap();
    terminal
        .after_auto_compaction_with_log("Third summary", None, Some(&mut journal))
        .await;
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.config.system, "New prefix\n\nNew appendix");
    assert_eq!(
        saved.context.instruction_range,
        Some("New prefix".len().."New prefix".len())
    );
    settings
        .directories
        .end_session(&cwd, EndReason::Other)
        .await;
    let observations = std::fs::read_to_string(cwd.join("compact-observations.jsonl")).unwrap();
    let events = observations
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|event| event["load_reason"] == "compact"
                && event["session_id"] == "fixture-session")
    );
    for file in [document, import] {
        assert!(
            events
                .iter()
                .any(|event| event["file_path"] == file.to_str().unwrap())
        );
    }
}

#[tokio::test]
async fn unrecorded_system_prompt_rereads_the_appendix_between_requests() {
    use std::path::PathBuf;

    struct PromptFileClient {
        path: PathBuf,
        seen: Arc<Mutex<Vec<String>>>,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for PromptFileClient {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, ModelError> {
            let mut seen = self.seen.lock().unwrap();
            seen.push(request.system.into());
            let (text, stop) = if seen.len() == 1 {
                std::fs::write(&self.path, "Updated appendix.").unwrap();
                ("Continue", StopReason::Continue)
            } else {
                ("Done", StopReason::EndTurn)
            };
            Ok(noa_code_core::Response {
                blocks: vec![Block::Text(text.into())],
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().to_owned();
    let path = cwd.join("appendix.txt");
    std::fs::write(&path, "Initial appendix.").unwrap();
    let options = Arc::new(crate::PromptOptions {
        replacement: (Some("Custom prefix.".into()), None),
        appendix: (None, Some(path.clone())),
        default: "Default".into(),
        snapshot: false,
        exclude_dynamic_sections: false,
    });
    let guide = "\n\nProject instructions.";
    let (system, range) = options.build(guide).unwrap();
    let mut directories = crate::settings::DirectorySettings::default();
    directories.configure_prompt(options, &system);
    {
        let mut update = directories.system_update.write().unwrap();
        update.range = range;
        update.request_appendix = "Runtime instructions.".into();
        update.policy = "\n\nPolicy.".into();
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let agent = Agent {
        client: Box::new(PromptFileClient {
            path,
            seen: seen.clone(),
        }),
        fallback: None,
        tools: vec![],
        system,
        system_update: directories.system_update.clone(),
        file_instructions: None,
        cx: noa_code_core::ToolContext { cwd: cwd.clone() },
        additional_directories: vec![],
        max_turns: 3,
        retry: retry(),
    };
    let mut terminal = Terminal::new(false, false, true, None);
    terminal.compaction_hooks = Some(CompactionHooks {
        sdk: None,
        files: noa_code_tools::ContextFiles::new(&cwd, &[], ".claude/skills"),
        input: directories.start_input(&cwd),
        prompt_id: None,
        cwd,
        directories,
    });
    let outcome = agent
        .run_from(Some("Continue."), vec![], None, &mut terminal, None)
        .await
        .unwrap();
    assert_eq!(outcome.stop, StopReason::EndTurn);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (prompt, appendix) in seen.iter().zip(["Initial appendix.", "Updated appendix."]) {
        let (fixed, dynamic) =
            noa_code_core::instruction_markdown::split_system_prompt(prompt).unwrap();
        assert_eq!(
            fixed,
            format!("Custom prefix.\n\nProject instructions.\n\n{appendix}")
        );
        assert_eq!(dynamic, "Runtime instructions.\n\nPolicy.");
    }
}

#[test]
fn idle_compaction_requires_the_token_minimum_and_an_unexpired_cache() {
    let started = Instant::now();
    let wall = SystemTime::UNIX_EPOCH;
    let request = IdleRequest {
        model: IdleModel {
            name: "fixture".into(),
            effort: "high".into(),
            thinking: ThinkingConfig::default(),
        },
        system: String::new(),
        tools: Vec::new(),
        catalog: None,
        messages: Vec::new(),
        started_at: started,
        started_wall: wall,
        tokens: IdleRequest::cached_tokens(&TokenUsage {
            input_tokens: Some(200_000),
            output_tokens: Some(100),
            cache_read_input_tokens: Some(190_000),
            ..TokenUsage::default()
        }),
        finished: true,
    };
    assert_eq!(
        request.deadline(200_100, started, wall),
        Some(started + Duration::from_secs(59 * 60))
    );
    assert_eq!(request.deadline(200_101, started, wall), None);
    assert_eq!(
        request.deadline(200_100, started + Duration::from_secs(3600), wall),
        None
    );
    assert_eq!(
        request.deadline(200_100, started, wall + Duration::from_secs(3600)),
        None
    );
    assert_eq!(
        IdleRequest::cached_tokens(&TokenUsage {
            input_tokens: Some(230_000),
            ..TokenUsage::default()
        }),
        None
    );
}

#[tokio::test]
async fn idle_compaction_reuses_the_native_tool_search_prefix_and_complete_history() {
    use noa_code_core::{Provider, Response, ToolContext};

    struct Snapshot {
        system: String,
        tools: Vec<ToolSpec>,
        search_name: String,
        definitions: Vec<ToolSpec>,
        messages: Vec<Message>,
    }

    struct CatalogModel(Arc<Mutex<Vec<Snapshot>>>);

    #[noa_code_core::async_trait]
    impl ModelClient for CatalogModel {
        fn selected_for_request(&self) -> Option<(&str, &dyn ModelClient)> {
            Some(("fixture", self))
        }

        async fn send(
            &self,
            _: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            panic!("native tool search catalog was lost")
        }

        async fn send_with_tool_search(
            &self,
            request: &Request<'_>,
            catalog: ToolSearchCatalog<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<(Response, TokenUsage), ModelError> {
            let mut snapshots = self.0.lock().unwrap();
            snapshots.push(Snapshot {
                system: request.system.into(),
                tools: request.tools.to_vec(),
                search_name: catalog.search_name.into(),
                definitions: catalog.definitions.to_vec(),
                messages: request.messages.to_vec(),
            });
            Ok((
                Response {
                    blocks: if snapshots.len() == 1 {
                        vec![
                            Block::Opaque {
                                provider: Provider::Anthropic,
                                raw: json!({"type":"thinking","thinking":"Reasoning","signature":"preserve-exactly"}),
                            },
                            Block::Text("Main answer".into()),
                        ]
                    } else {
                        vec![Block::Text("Idle summary".into())]
                    },
                    stop: StopReason::EndTurn,
                    cached_input_tokens: Some(190_000),
                },
                TokenUsage {
                    input_tokens: Some(200_000),
                    output_tokens: Some(100),
                    cache_read_input_tokens: Some(190_000),
                    ..TokenUsage::default()
                },
            ))
        }
    }

    struct SearchTool(Vec<ToolSpec>);

    #[noa_code_core::async_trait]
    impl Tool for SearchTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "ToolSearch".into(),
                description: "Search available tools".into(),
                input_schema: json!({"type":"object"}),
            }
        }

        fn tool_search_catalog(&self) -> Option<ToolSearchCatalog<'_>> {
            Some(ToolSearchCatalog {
                search_name: "ToolSearch",
                definitions: &self.0,
            })
        }

        async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
            panic!("compaction must not execute tools")
        }
    }

    let snapshots = Arc::new(Mutex::new(Vec::new()));
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut runtime = Runtime {
        agent: Agent {
            client: Box::new(CatalogModel(snapshots.clone())),
            fallback: None,
            tools: vec![Box::new(SearchTool(vec![ToolSpec {
                name: "mcp__docs__read".into(),
                description: "Read repository documentation".into(),
                input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
            }]))],
            system: "Fixed instructions".into(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext {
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
    terminal.prepare_idle_compaction(Some(IdleModel {
        name: "fixture".into(),
        effort: "high".into(),
        thinking: ThinkingConfig::default(),
    }));
    let outcome = runtime
        .agent
        .run("Inspect the repository", &mut terminal)
        .await
        .unwrap();
    let request = terminal.take_idle_request().unwrap();
    assert!(request.finished);
    assert_eq!(request.messages, outcome.messages);
    runtime.agent.tools.clear();
    let mut journal = SessionJournal::default();
    let result = runtime
        .compact_while_idle(request, &mut journal, &mut terminal)
        .await
        .unwrap();
    assert!(matches!(result, Compaction::Summary(summary) if summary == "Idle summary"));
    let snapshots = snapshots.lock().unwrap();
    let [main, compact] = snapshots.as_slice() else {
        panic!("expected one main request and one compaction request")
    };
    assert_eq!(compact.system, main.system);
    assert_eq!(compact.tools, main.tools);
    assert_eq!(compact.search_name, main.search_name);
    assert_eq!(compact.definitions, main.definitions);
    assert_eq!(main.messages, outcome.messages[..main.messages.len()]);
    assert_eq!(compact.messages.len(), outcome.messages.len() + 1);
    assert_eq!(compact.messages[..outcome.messages.len()], outcome.messages);
    assert!(
        noa_code_agent::response_text(&compact.messages.last().unwrap().blocks)
            .contains("Summarize the conversation")
    );
    assert_eq!(journal.recorded_usage().len(), 1);
    assert_eq!(
        journal.recorded_usage()[0].tokens.cache_read_input_tokens,
        Some(190_000),
    );
    terminal.on_request_context_with_tool_search(
        &Request {
            system: "Next request",
            tools: &[],
            messages: &[],
        },
        None,
        &[],
        false,
        &[],
    );
    assert!(terminal.take_idle_request().unwrap().catalog.is_none());
}
