use super::*;

#[tokio::test]
async fn main_turn_saves_auto_memory_and_a_new_session_recalls_it() {
    use crate::settings::{InstructionSettings, Settings};
    use noa_code_agent::InstructionSources;
    use serde_json::{Value, json};

    struct MemoryModel {
        index: std::path::PathBuf,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for MemoryModel {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, ModelError> {
            let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
                [Block::Text(text)] if text.contains("Save the preference") => {
                    assert!(
                        request
                            .system
                            .contains(self.index.parent().unwrap().to_str().unwrap())
                    );
                    (
                        vec![Block::ToolCall {
                            id: "save".into(),
                            name: "write".into(),
                            input: json!({"path":self.index,"content":"---\nname: Fixture memory\n---\n- Use fixture style.\n"}),
                        }],
                        StopReason::ToolUse,
                    )
                }
                [Block::Text(text)] if text.contains("Recall the preference") => {
                    assert!(request.system.contains("- Use fixture style."));
                    (
                        vec![Block::Text("Use fixture style.".into())],
                        StopReason::EndTurn,
                    )
                }
                [
                    Block::ToolResult {
                        is_error, content, ..
                    },
                ] => {
                    assert!(!is_error, "{content}");
                    (
                        vec![Block::Text("Preference saved.".into())],
                        StopReason::EndTurn,
                    )
                }
                blocks => panic!("unexpected memory test input: {blocks:?}"),
            };
            Ok(noa_code_core::Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let folder = noa_code_tools::tempdir().unwrap();
    let cwd = folder.path().join("project");
    std::fs::create_dir(&cwd).unwrap();
    let memory = folder.path().join("config/memory");
    let index = memory.join("MEMORY.md");
    let overrides = json!({"autoMemoryDirectory":memory,"autoMemoryEnabled":true});
    for (task, answer) in [
        ("Save the preference", "Preference saved."),
        ("Recall the preference", "Use fixture style."),
    ] {
        let sources = InstructionSources::default();
        let mut settings = Settings::load_with_managed(
            &cwd,
            None,
            sources,
            Some(("fixture".into(), overrides.as_object().unwrap().clone())),
            &folder.path().join("policy"),
        )
        .unwrap();
        let loader = InstructionSettings::new(&cwd, None, &settings, sources, true, None).unwrap();
        let system = loader.primary().unwrap();
        settings
            .directories
            .configure_instructions(loader, 0..system.len(), &[])
            .unwrap();
        let rules = settings.permissions.clone();
        rules
            .set_mode(Some(noa_code_tools::ClaudePermissionMode::Manual))
            .unwrap();
        let base = noa_code_tools::PermissionMode::WorkspaceWrite;
        let tools = noa_code_tools::session_tools_with_file_feedback(
            base,
            |_| false,
            Default::default(),
            rules.clone(),
            None,
            None,
        )
        .0;
        let directories = settings.directories;
        let runtime = Runtime {
            forks: Default::default(),
            agent: Agent {
                client: Box::new(MemoryModel {
                    index: index.clone(),
                }),
                fallback: None,
                tools,
                system,
                system_update: directories.system_update.clone(),
                file_instructions: None,
                cx: noa_code_core::ToolContext { cwd: cwd.clone() },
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
                directories.system_update.clone(),
                Vec::new(),
            ),
            checkpoints: None,
            workflows: Default::default(),
            code_mode: crate::code_mode::CodeModeState::Off,
        };
        let mut terminal = Terminal::new(false, false, true, None);
        terminal.compaction_hooks = Some(CompactionHooks {
            sdk: None,
            files: noa_code_tools::ContextFiles::new(&cwd, &[], ".claude/skills"),
            input: Value::Null,
            prompt_id: None,
            cwd: cwd.clone(),
            directories,
        });
        let mut state = crate::sessions::ConversationState::new(None);
        let turn = Box::pin(runtime.run_turn(
            Some(&tui::Task::new(task.into())),
            None,
            state.history.clone(),
            &mut terminal,
            &mut state.journal,
        ))
        .await
        .unwrap();
        assert_eq!(state.finish(turn, false).unwrap().final_text, answer);
    }
    let saved = std::fs::read_to_string(index).unwrap();
    let (header, content) = noa_code_core::frontmatter::frontmatter(&saved).unwrap();
    assert_eq!(content, "- Use fixture style.\n");
    let modified = noa_code_core::frontmatter::scalar_field(header, "modified").unwrap();
    assert_eq!(modified.len(), 24, "{modified}");
    assert_eq!(modified.as_bytes()[10], b'T', "{modified}");
    assert!(modified.ends_with('Z'), "{modified}");
}

#[tokio::test]
async fn standard_turns_restore_file_reads_on_resume_and_rewind_them_with_the_conversation() {
    let folder = noa_code_tools::tempdir().unwrap();
    let cwd = folder.path().canonicalize().unwrap();
    let path = cwd.join("fixture.txt");
    std::fs::write(&path, "original\n").unwrap();
    let base = noa_code_tools::PermissionMode::Full;
    let system_update = Arc::default();
    let runtime = Runtime {
        forks: Default::default(),
        agent: Agent {
            client: Box::new(noa_code_agent::PlanningClient::new(
                noa_code_agent::FallbackModel {
                    model: "claude-opus-4-6".into(),
                    client: Box::new(FileToolClient),
                },
                None,
                || false,
            )),
            fallback: None,
            tools: noa_code_tools::default_tools(base, |_| true, Default::default()),
            system: String::new(),
            system_update: Arc::clone(&system_update),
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
        patterns: vec![],
        permissions: crate::permission_controls::Controls::new(
            Arc::default(),
            base,
            "default",
            false,
            (false, false),
            system_update,
            vec![],
        ),
        checkpoints: None,
        workflows: Default::default(),
        code_mode: crate::code_mode::CodeModeState::Off,
    };
    let mut terminal = Terminal::new(false, false, true, None);
    let mut state = crate::sessions::ConversationState::new(None);
    let run = async |command: &str,
                     terminal: &mut Terminal,
                     state: &mut crate::sessions::ConversationState| {
        let turn = runtime
            .run_turn(
                Some(&tui::Task::new(command.into())),
                None,
                state.history.clone(),
                terminal,
                &mut state.journal,
            )
            .await
            .unwrap();
        state.finish(turn, false).unwrap().final_text
    };
    let unread = run("edit", &mut terminal, &mut state).await;
    assert!(unread.contains("File has not been read yet"), "{unread}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "original\n");
    let before_read = state.history.0.len();
    let read = run("read", &mut terminal, &mut state).await;
    assert!(read.contains("original"), "{read}");
    let transcript = folder.path().join("session.jsonl");
    state
        .save(
            &transcript,
            &noa_code_agent::SessionConfig {
                cwd: runtime.agent.cx.cwd.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "high".into(),
                permissions: "default".into(),
                compaction: false,
                system: "Fixture".into(),
                agent: None,
            },
        )
        .unwrap();
    assert!(
        std::fs::read_to_string(&transcript)
            .unwrap()
            .lines()
            .any(|line| {
                serde_json::from_str::<Value>(line)
                    .unwrap()
                    .get("file_reads")
                    .is_some()
            })
    );
    drop(state);
    let session = noa_code_agent::Session::open(&transcript).unwrap();
    let mut state = crate::sessions::ConversationState::new(Some(session));
    let mut terminal = Terminal::new(false, false, true, None);
    terminal
        .restore_file_reads(state.journal.context())
        .unwrap();
    let fork = folder.path().join("fork.jsonl");
    state.journal.branch(&fork, "Read history branch").unwrap();
    let original = noa_code_agent::Session::read(&transcript).unwrap();
    let branch = noa_code_agent::Session::read(&fork).unwrap();
    assert!(original.context.file_reads.is_some());
    assert_eq!(original.context.file_reads, branch.context.file_reads);
    let edit = run("edit", &mut terminal, &mut state).await;
    assert!(edit.contains("updated fixture.txt"), "{edit}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "updated\n");
    let original = noa_code_agent::Session::read(&transcript).unwrap();
    let branch = noa_code_agent::Session::read(&fork).unwrap();
    assert_ne!(original.context.file_reads, branch.context.file_reads);

    drop(state);
    std::fs::write(&path, "original\nupdated on disk\n").unwrap();
    let session = noa_code_agent::Session::open(&fork).unwrap();
    let mut state = crate::sessions::ConversationState::new(Some(session));
    let mut terminal = Terminal::new(false, false, true, None);
    terminal
        .restore_file_reads(state.journal.context())
        .unwrap();
    let stale = run("edit", &mut terminal, &mut state).await;
    assert!(stale.contains("File changed since it was read"), "{stale}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "original\nupdated on disk\n"
    );

    state.rewind(before_read).unwrap();
    terminal.reset_conversation();
    terminal
        .restore_file_reads(state.journal.context())
        .unwrap();
    assert!(state.journal.context().file_reads.is_none());
    std::fs::write(&path, "original\n").unwrap();
    let unread = run("edit", &mut terminal, &mut state).await;
    assert!(unread.contains("File has not been read yet"), "{unread}");
    drop(state);
    let session = noa_code_agent::Session::open(&fork).unwrap();
    let mut state = crate::sessions::ConversationState::new(Some(session));
    assert!(state.journal.context().file_reads.is_none());

    let shell = crate::sdk_hooks::MainShell {
        directories: Default::default(),
        input: serde_json::json!({}),
        sdk: None,
    };
    let bash = noa_code_tools::Bash::new(base, |_| true, Default::default());
    Box::pin(crate::shell_mode::run(
        "cat fixture.txt",
        Some(bash),
        &runtime.agent.cx,
        shell,
        (&mut state, terminal.file_read_state.clone()),
        None,
        (false, None),
    ))
    .await
    .unwrap();
    drop(state);
    let session = noa_code_agent::Session::open(&fork).unwrap();
    let mut state = crate::sessions::ConversationState::new(Some(session));
    let mut terminal = Terminal::new(false, false, true, None);
    terminal
        .restore_file_reads(state.journal.context())
        .unwrap();
    let edit = run("edit", &mut terminal, &mut state).await;
    assert!(edit.contains("updated fixture.txt"), "{edit}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "updated\n");
    let line = format!("{}\n", "z".repeat(99));
    std::fs::write(&path, line.repeat(1800)).unwrap();
    let large = run("read-large", &mut terminal, &mut state).await;
    assert_eq!(large.lines().count(), 1800);
    assert_eq!(
        large.lines().last(),
        Some(format!("1800\t{}", line.trim_end()).as_str())
    );
}
