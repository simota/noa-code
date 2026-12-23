use super::*;

#[tokio::test]
async fn model_forks_inherit_the_request_and_restore_their_saved_worktrees() {
    #[derive(Clone)]
    struct ForkModel {
        allowed: bool,
        release: Arc<tokio::sync::Notify>,
        note: PathBuf,
        parent_prompt: String,
        original_file: PathBuf,
        worktree_changes: Option<bool>,
        effort: String,
        turn_effort: Option<TurnEffort>,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for ForkModel {
        fn request_effort(&self) -> Option<String> {
            self.turn_effort
                .as_ref()
                .and_then(|resolve| resolve("claude-opus-4-6", &self.effort))
                .or_else(|| Some(self.effort.clone()))
        }

        fn with_fork_effort(&self, base: &str, effort: TurnEffort) -> Option<Box<dyn ModelClient>> {
            let mut fork = self.clone();
            fork.effort = base.into();
            fork.turn_effort = Some(effort);
            Some(Box::new(fork))
        }

        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            assert!(request.system.contains("Parent memory fixture."));
            let agent = request
                .tools
                .iter()
                .find(|spec| spec.name == "Agent")
                .unwrap();
            assert_eq!(agent.description.contains("- fork:"), self.allowed);
            let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
                [Block::Text(task)] if task == &self.parent_prompt => {
                    let mut input = json!({"description":"Remember note","name":"note-fork","subagent_type":"fork","prompt":"Write the note"});
                    if self.worktree_changes.is_some() {
                        input["isolation"] = json!("worktree");
                    }
                    assert_eq!(self.request_effort().as_deref(), Some("low"));
                    (
                        vec![Block::ToolCall {
                            id: "launch-fork".into(),
                            name: "Agent".into(),
                            input,
                        }],
                        StopReason::ToolUse,
                    )
                }
                [Block::Text(task)] if task.ends_with("Ask the fork to continue.") => (
                    vec![Block::ToolCall {
                        id: "resume-fork".into(),
                        name: "SendMessage".into(),
                        input: json!({"to":"note-fork","message":"Continue in the same worktree."}),
                    }],
                    StopReason::ToolUse,
                ),
                [
                    Block::ToolResult {
                        call_id,
                        content,
                        is_error,
                        ..
                    },
                ] if call_id == "resume-fork" => {
                    assert!(!is_error, "{content:?}");
                    (
                        vec![Block::Text("Follow-up delivered.".into())],
                        StopReason::EndTurn,
                    )
                }
                [Block::Text(task)] if task.ends_with("Write the note") => {
                    self.release.notified().await;
                    assert_eq!(self.request_effort().as_deref(), Some("low"));
                    assert_eq!(request.messages.len(), 2);
                    assert_eq!(
                        request.messages[0].blocks,
                        [Block::Text(self.parent_prompt.clone())]
                    );
                    let write_note = Block::ToolCall {
                        id: "fork-write".into(),
                        name: "write".into(),
                        input: json!({"path":self.note,"content":"Shared memory.\n"}),
                    };
                    let blocks = if let Some(dirty) = self.worktree_changes {
                        assert!(task.starts_with(
                            "This fork's working directory is the isolated Git worktree"
                        ));
                        let outside = Block::ToolCall {
                            id: "origin-write".into(),
                            name: "write".into(),
                            input: json!({"path":self.original_file,"content":"Escaped worktree.\n"}),
                        };
                        if dirty {
                            vec![write_note, outside]
                        } else {
                            vec![outside]
                        }
                    } else {
                        vec![Block::ToolCall {
                            id: "fork-skill".into(),
                            name: "Skill".into(),
                            input: json!({"skill":"fork-effort"}),
                        }]
                    };
                    (blocks, StopReason::ToolUse)
                }
                [
                    Block::ToolResult {
                        call_id,
                        content,
                        is_error,
                        ..
                    },
                ] if call_id == "fork-skill" => {
                    assert!(!is_error, "{content}");
                    assert!(content.contains("Fork skill effort is high."), "{content}");
                    assert_eq!(self.request_effort().as_deref(), Some("high"));
                    (
                        vec![Block::ToolCall {
                            id: "fork-write".into(),
                            name: "write".into(),
                            input: json!({"path":self.note,"content":"Shared memory.\n"}),
                        }],
                        StopReason::ToolUse,
                    )
                }
                [
                    Block::ToolResult {
                        call_id, is_error, ..
                    },
                ] if call_id == "launch-fork" => {
                    assert_eq!(*is_error, !self.allowed);
                    (
                        vec![Block::Text("Parent finished.".into())],
                        StopReason::EndTurn,
                    )
                }
                [
                    Block::ToolResult {
                        call_id,
                        is_error: false,
                        ..
                    },
                ] if call_id == "fork-write" => (
                    vec![Block::Text("Fork wrote its note.".into())],
                    StopReason::EndTurn,
                ),
                [
                    Block::ToolResult {
                        call_id,
                        is_error: true,
                        ..
                    },
                ] if call_id == "origin-write" => (
                    vec![Block::Text("Fork made no changes.".into())],
                    StopReason::EndTurn,
                ),
                [
                    Block::ToolResult {
                        call_id: inside,
                        is_error: false,
                        ..
                    },
                    Block::ToolResult {
                        call_id: outside,
                        is_error: true,
                        ..
                    },
                ] if inside == "fork-write" && outside == "origin-write" => (
                    vec![Block::Text("Fork wrote in its worktree.".into())],
                    StopReason::EndTurn,
                ),
                [Block::Text(task)] if task == "Continue in the same worktree." => {
                    let prior_work = if self.worktree_changes == Some(true) {
                        "Fork wrote in its worktree."
                    } else {
                        "Fork made no changes."
                    };
                    assert!(request.messages.iter().any(|message| {
                        matches!(message.blocks.as_slice(), [Block::Text(text)] if text == prior_work)
                    }));
                    (
                        vec![
                            Block::ToolCall {
                                id: "followup-write".into(),
                                name: "write".into(),
                                input: json!({"path":"followup.md","content":"Resumed work.\n"}),
                            },
                            Block::ToolCall {
                                id: "followup-escape".into(),
                                name: "write".into(),
                                input: json!({"path":self.original_file,"content":"Escaped on resume.\n"}),
                            },
                        ],
                        StopReason::ToolUse,
                    )
                }
                [
                    Block::ToolResult {
                        call_id: inside,
                        is_error: false,
                        ..
                    },
                    Block::ToolResult {
                        call_id: outside,
                        is_error: true,
                        ..
                    },
                ] if inside == "followup-write" && outside == "followup-escape" => (
                    vec![Block::Text("Fork resumed in its worktree.".into())],
                    StopReason::EndTurn,
                ),
                blocks => panic!("unexpected fork fixture input: {blocks:?}"),
            };
            Ok(Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    for (fork_mode, denied, worktree_changes) in [
        ("1", false, None),
        ("1", true, None),
        ("0", false, None),
        ("1", false, Some(true)),
        ("1", false, Some(false)),
    ] {
        let allowed = fork_mode == "1" && !denied;
        let fixture = noa_code_tools::tempdir().unwrap();
        let cwd = fixture.path().canonicalize().unwrap().join("workspace");
        let memory = fixture.path().join("memory");
        fs::create_dir(&cwd).unwrap();
        fs::create_dir(&memory).unwrap();
        fs::write(memory.join("MEMORY.md"), "Parent memory fixture.\n").unwrap();
        if worktree_changes.is_none() {
            let skill = cwd.join(".claude/skills/fork-effort");
            fs::create_dir_all(&skill).unwrap();
            fs::write(
                skill.join("SKILL.md"),
                "---\ndescription: Fork test\neffort: xhigh\n---\nFork skill effort is ${CLAUDE_EFFORT}.\n",
            )
            .unwrap();
        }
        let original_file = cwd.join("original.txt");
        if worktree_changes.is_some() {
            fs::write(&original_file, "Original.\n").unwrap();
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["add", "original.txt"][..],
                &[
                    "-c",
                    "user.name=Fixture",
                    "-c",
                    "user.email=fixture@example.invalid",
                    "commit",
                    "-qm",
                    "fixture",
                ][..],
            ] {
                let output = worktree::git(&cwd).args(args).output().unwrap();
                assert!(
                    output.status.success(),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        let deny = if denied {
            json!(["Agent(fork)"])
        } else {
            json!([])
        };
        let allow = if worktree_changes.is_some() {
            json!(["Write"])
        } else {
            json!([])
        };
        let overrides = json!({"autoMemoryDirectory": memory, "autoMemoryEnabled": true,
            "env": {"CLAUDE_CODE_FORK_SUBAGENT":fork_mode}, "permissions": {"deny":deny,"allow":allow}});
        let sources = noa_code_agent::InstructionSources::default();
        let mut settings = settings::Settings::load_with_managed(
            &cwd,
            None,
            sources,
            Some(("fixture".into(), overrides.as_object().unwrap().clone())),
            &fixture.path().join("managed"),
        )
        .unwrap();
        let loader =
            settings::InstructionSettings::new(&cwd, None, &settings, sources, true, None).unwrap();
        let system = loader.primary().unwrap();
        settings
            .directories
            .configure_instructions(loader, 0..system.len(), &[])
            .unwrap();
        let rules = settings.permissions.clone();
        rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
        let mut delegator = revival_delegator(&cwd, &cwd, json!({}));
        delegator.settings = settings.clone();
        delegator.max_turns = 3;
        let background = delegator.background.clone();
        let base = if worktree_changes.is_some() {
            PermissionMode::Full
        } else {
            PermissionMode::WorkspaceWrite
        };
        delegator.permissions = base;
        let mut tools = noa_code_tools::session_tools_with_file_feedback(
            base,
            |_| false,
            Default::default(),
            rules.clone(),
            None,
            None,
        )
        .0;
        tools.push(delegator.context_files.skill_tool());
        let followups = Followups::default();
        let store = Store::new(fixture.path().join("subagents"), "parent");
        *followups.directory.lock().unwrap() = Some(store.clone());
        let runner = delegator.attach(&mut tools, Vec::new(), Some(followups.clone()));
        let forks = ConversationForks::new(
            &settings,
            true,
            &mut tools,
            shutdown::Recording::default(),
            &followups,
        );
        let release = Arc::new(tokio::sync::Notify::new());
        let note = if worktree_changes.is_some() {
            PathBuf::from("fork.md")
        } else {
            memory.join("fork.md")
        };
        let model: Arc<dyn ModelClient> = Arc::new(ForkModel {
            allowed,
            release: release.clone(),
            note: note.clone(),
            original_file: original_file.clone(),
            worktree_changes,
            effort: "low".into(),
            turn_effort: None,
            parent_prompt: format!(
                "<environment>\nworking directory: {}\n</environment>\n\nStart a fork",
                cwd.display()
            ),
        });
        let directories = settings.directories;
        let runtime = runtime::Runtime {
            agent: Agent {
                client: Box::new(model.clone()),
                fallback: None,
                tools,
                system,
                system_update: directories.system_update.clone(),
                file_instructions: None,
                cx: ToolContext { cwd: cwd.clone() },
                additional_directories: Vec::new(),
                max_turns: 2,
                retry: runtime::retry(),
            },
            forks,
            skill_runner: Some(runner),
            verification: None,
            reviewer: None,
            review_allowed: false,
            patterns: Vec::new(),
            checkpoints: None,
            workflows: Default::default(),
            code_mode: crate::code_mode::CodeModeState::Off,
            permissions: crate::permission_controls::Controls::new(
                rules,
                base,
                "default",
                false,
                (false, false),
                directories.system_update.clone(),
                Vec::new(),
            ),
        };
        let mut terminal = runtime::Terminal::new(false, false, true, None);
        terminal.live_background = true;
        terminal.background = background.clone();
        terminal.compaction_hooks = Some(sdk_hooks::CompactionHooks {
            sdk: None,
            files: ContextFiles::new(&cwd, &[], ".claude/skills"),
            input: Value::Null,
            prompt_id: None,
            cwd: cwd.clone(),
            directories,
        });
        let mut journal = SessionJournal::default();
        let task = tui::Task::new("Start a fork".into());
        let turn = Box::pin(runtime.run_turn(
            Some(&task),
            None,
            (vec![], None),
            &mut terminal,
            &mut journal,
        ))
        .await
        .unwrap();
        let runtime::Turn::Finished(outcome) = turn else {
            panic!("parent did not finish")
        };
        assert_eq!(outcome.final_text, "Parent finished.");
        assert!(
            outcome
                .messages
                .iter()
                .flat_map(|message| &message.blocks)
                .all(|block| {
                    !matches!(block, Block::ToolCall { id, .. } if id == "fork-write")
                })
        );
        release.notify_one();
        assert_eq!(background.wait_for_report().await, allowed);
        assert_eq!(model.request_effort().as_deref(), Some("low"));
        match worktree_changes {
            Some(dirty) => {
                assert_eq!(fs::read_to_string(&original_file).unwrap(), "Original.\n");
                assert!(!cwd.join(&note).exists());
                let notification = background.notifications().pop().unwrap();
                let worktrees: Vec<_> = fs::read_dir(cwd.join(".claude/worktrees"))
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect();
                if dirty {
                    assert!(
                        notification.contains("Fork wrote in its worktree."),
                        "{notification}"
                    );
                    assert_eq!(worktrees.len(), 1);
                    assert_eq!(
                        fs::read_to_string(worktrees[0].join(&note)).unwrap(),
                        "Shared memory.\n"
                    );
                    assert!(
                        notification.contains(&format!("Worktree: {}", worktrees[0].display())),
                        "{notification}"
                    );
                } else {
                    assert!(
                        notification.contains("Temporary worktree removed after a clean run."),
                        "{notification}"
                    );
                    assert!(worktrees.is_empty(), "{worktrees:?}");
                }
                let id = notification
                    .lines()
                    .find_map(|line| line.strip_prefix("Agent ID: "))
                    .unwrap();
                let before = noa_code_agent::Session::read(&store.transcript(id)).unwrap();
                runtime.forks.resumes.0.lock().unwrap().clear();
                let task = tui::Task::new("Ask the fork to continue.".into());
                let turn = Box::pin(runtime.run_turn(
                    Some(&task),
                    None,
                    (outcome.messages, Some(outcome.stop)),
                    &mut terminal,
                    &mut journal,
                ))
                .await
                .unwrap();
                let runtime::Turn::Finished(outcome) = turn else {
                    panic!("parent did not finish")
                };
                assert_eq!(outcome.final_text, "Follow-up delivered.");
                assert!(background.wait_for_report().await);
                let resumed = background.notifications().pop().unwrap();
                assert!(
                    resumed.contains("Fork resumed in its worktree."),
                    "{resumed}"
                );
                assert!(resumed.contains(id), "{resumed}");
                assert_eq!(
                    store
                        .saved_subagent(id)
                        .unwrap()
                        .parent_tool_use_id
                        .as_deref(),
                    Some("launch-fork")
                );
                let after = noa_code_agent::Session::read(&store.transcript(id)).unwrap();
                assert!(after.messages.starts_with(&before.messages));
                assert!(after.messages.len() > before.messages.len());
                assert_eq!(fs::read_to_string(original_file).unwrap(), "Original.\n");
                assert!(!cwd.join("followup.md").exists());
                let resumed_worktrees: Vec<_> = fs::read_dir(cwd.join(".claude/worktrees"))
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect();
                assert_eq!(resumed_worktrees.len(), 1);
                if dirty {
                    assert_eq!(resumed_worktrees, worktrees);
                }
                assert_eq!(
                    fs::read_to_string(resumed_worktrees[0].join("followup.md")).unwrap(),
                    "Resumed work.\n"
                );
            }
            None if allowed => {
                assert_eq!(fs::read_to_string(note).unwrap(), "Shared memory.\n");
                let notification = background.notifications().pop().unwrap();
                assert!(
                    notification.contains("Fork wrote its note."),
                    "{notification}"
                );
                let id = notification
                    .lines()
                    .find_map(|line| line.strip_prefix("Agent ID: "))
                    .unwrap();
                let saved = noa_code_agent::Session::read(&store.transcript(id)).unwrap();
                assert_eq!(saved.config.effort, "low");
                assert_eq!(saved.context.turn_effort.as_deref(), Some("xhigh"));
            }
            None => assert!(!note.exists()),
        }
    }
}

#[tokio::test]
async fn side_question_fork_launches_with_the_selected_exchange_and_parent_context() {
    struct ForkModel(Arc<Mutex<Vec<Message>>>);

    #[noa_code_core::async_trait]
    impl ModelClient for ForkModel {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            *self.0.lock().unwrap() = request.messages.to_vec();
            Ok(Response {
                blocks: vec![Block::Text("Checked by the fork.".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: None,
            })
        }
    }

    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path().to_owned();
    let sent = Arc::new(Mutex::new(Vec::new()));
    let parent = vec![Message {
        role: Role::User,
        blocks: vec![Block::Text("Parent investigation".into())],
    }];
    let (history, prompt) = crate::side_questions::fork_seed(
        parent.clone(),
        crate::side_questions::Exchange {
            question: "Where is the config?".into(),
            answer: "Probably config.toml.".into(),
        },
    );
    let fork = ConversationFork {
        agent: Agent {
            client: Box::new(ForkModel(sent.clone())),
            fallback: None,
            tools: Vec::new(),
            system: "Fork fixture.".into(),
            system_update: Default::default(),
            file_instructions: None,
            cx: ToolContext { cwd: cwd.clone() },
            additional_directories: Vec::new(),
            max_turns: 2,
            retry: runtime::retry(),
        },
        config: SessionConfig {
            cwd,
            provider: "anthropic".into(),
            model: "claude-opus-4-6".into(),
            effort: "medium".into(),
            permissions: "default".into(),
            compaction: false,
            system: "Fork fixture.".into(),
            agent: None,
        },
        history,
        compaction: None,
        read_state: ReadState::default(),
        memory: None,
        hooks: None,
        parent_tool_use_id: None,
        skill_shell: SkillShellRuntime::default(),
        skill_model: None,
        usage: SessionJournal::default().usage_recorder(),
        planning: false,
        policy: None,
    };
    let tasks = background_tasks::Tasks::default();
    let forks = ConversationForks {
        enabled: true,
        ..Default::default()
    };
    let result = forks
        .launch(fork, prompt, &tasks, &Followups::default())
        .unwrap();
    assert!(!result.is_error, "{}", result.content);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), tasks.wait_for_report())
            .await
            .unwrap()
    );
    let messages = sent.lock().unwrap();
    assert_eq!(&messages[..1], &parent);
    assert_eq!(messages[1].role, Role::User);
    assert_eq!(
        messages[1].blocks,
        vec![Block::Text("Side question: Where is the config?".into())]
    );
    assert_eq!(messages[2].role, Role::Assistant);
    assert_eq!(
        messages[2].blocks,
        vec![Block::Text("Probably config.toml.".into())]
    );
    assert!(response_text(&messages[3].blocks).contains("Verify the earlier answer"));
}
