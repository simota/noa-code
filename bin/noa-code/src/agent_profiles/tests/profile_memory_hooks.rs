use super::*;

#[tokio::test]
async fn subagent_uses_its_profile_memory_without_inheriting_the_parents() {
    struct MemoryModel {
        own: PathBuf,
        parent: PathBuf,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for MemoryModel {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            let (blocks, stop) = match request.messages.last().unwrap().blocks.as_slice() {
                [Block::Text(_)] => {
                    assert!(request.system.contains("Fixture agent preference."));
                    assert!(!request.system.contains(self.parent.to_str().unwrap()));
                    let calls = [("own", &self.own), ("parent", &self.parent)]
                        .into_iter()
                        .map(|(id, path)| Block::ToolCall {
                            id: id.into(),
                            name: "write".into(),
                            input: json!({"path":path,"content":"A new note.\n"}),
                        })
                        .collect();
                    (calls, StopReason::ToolUse)
                }
                [
                    Block::ToolResult {
                        is_error: false, ..
                    },
                    Block::ToolResult { is_error: true, .. },
                ] => (
                    vec![Block::Text("Memory updated.".into())],
                    StopReason::EndTurn,
                ),
                blocks => panic!("unexpected tool results: {blocks:?}"),
            };
            Ok(Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().join("project");
    let home = workspace.path().join("config");
    let parent = home.join("parent-memory");
    fs::create_dir_all(&parent).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    let cx = ToolContext { cwd: cwd.clone() };
    let definitions = from_flag(
        Some(OsStr::new(
            r#"{"reviewer":{"description":"Review","prompt":"Review files.","memory":"user"}}"#,
        )),
        false,
    )
    .unwrap();
    let rules = Arc::new(PermissionRules::default());
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let catalog = Catalog::new(
        cwd.clone(),
        Some(home),
        true,
        definitions,
        false,
        false,
        rules.clone(),
    );
    let profiles = catalog.refresh(&[]);
    let memory = catalog
        .profile_memory(&cwd, "reviewer", &profiles["reviewer"])
        .unwrap();
    fs::write(
        memory.path().join("MEMORY.md"),
        "Fixture agent preference.\n",
    )
    .unwrap();
    let own = memory.path().join("note.md");
    let outside = parent.join("note.md");
    let agent = Agent {
        client: Box::new(MemoryModel {
            own: own.clone(),
            parent: outside.clone(),
        }),
        fallback: None,
        tools: noa_code_tools::session_tools_with_file_feedback(
            PermissionMode::WorkspaceWrite,
            |_| false,
            ProtectedPaths::default(),
            rules.clone(),
            None,
            None,
        )
        .0,
        system: String::new(),
        system_update: Default::default(),
        file_instructions: None,
        cx,
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: runtime::retry(),
    };
    let memory = apply_memory_prompt(&agent, &rules, Some(memory));
    let outcome = noa_code_tools::memory::with_directory(
        Some(MemoryDirectory::new(&parent, false).unwrap()),
        run_child(
            &agent,
            "Review the fixture.",
            (Some("child"), "reviewer"),
            (Vec::new(), None),
            QuietAgent::new(None, None, false, background_tasks::Tasks::default(), None)
                .with_memory(memory),
            None,
        ),
    )
    .await
    .unwrap();
    assert_eq!(outcome.final_text, "Memory updated.");
    assert_eq!(fs::read_to_string(own).unwrap(), "A new note.\n");
    assert!(!outside.exists());
}

#[tokio::test]
async fn subagent_profile_hooks_run_with_session_hooks_and_keep_parent_profile_separate() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let skill = cwd.join(".claude/skills/guarded-fixture");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        "---\ndescription: Check a fixture\nallowed-tools: Bash(touch *)\n---\n!`touch skill-command`\n",
    )
    .unwrap();
    let tasks = background_tasks::Tasks::default();
    let rules = Arc::new(PermissionRules::default());
    let approve = |_: noa_code_tools::ApprovalRequest<'_>| true;
    let mut directories = settings::DirectorySettings::default();
    let settings = json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[
        {"type":"command","command":"cat > session-pre.json"}
    ]}]}});
    directories.configure_hooks(settings.as_object().unwrap(), true, cwd);
    let parent = json!({"PreToolUse":[{"matcher":"Bash","hooks":[
        {"type":"command","command":"cat > parent-pre.json"}
    ]}]});
    directories.replace_agent_hooks(cwd, parent.as_object().unwrap().clone());
    let root_hooks = sdk_hooks::Hooks::default().tool_interceptor(false, &directories, || {
        sdk_hooks::ToolSession {
            host: None,
            session_id: "fixture-session".into(),
            transcript_path: cwd.join("parent.jsonl"),
            cwd: cwd.into(),
            permissions: crate::permission_controls::Controls::new(
                rules.clone(),
                PermissionMode::Full,
                "default",
                false,
                (false, false),
                Default::default(),
                Vec::new(),
            ),
            rules,
            permission_host: false,
            mcp_permission_prompt: None,
            deny_unanswered_permissions: false,
            approve,
            print: true,
            approval_terminal: false,
            mcp: Default::default(),
            agent_type: Some("parent".into()),
            background: tasks.clone(),
            stop_hook_cap: 0,
            auto_classifier: None,
            auto_fallback: Default::default(),
            auto_compaction: false,
            compaction_disabled: false,
        }
    });
    let profile = json!({
        "PreSkillShellCommand":[{"hooks":[
            {"type":"command","command":"cat > child-skill-shell.json; echo 'child skill blocked' >&2; exit 2"}
        ]}],
        "PreToolUse":[{"matcher":"Bash","hooks":[
            {"type":"command","command":"cat > child-pre.json; echo blocked >&2; exit 2"}
        ]}],
        "Stop":[{"matcher":"ignored","hooks":[{"type":"command","command":"cat > child-stop.json"}]}]
    });
    let bash = noa_code_tools::Bash::new(PermissionMode::Full, approve, ProtectedPaths::default());
    let files = ContextFiles::new(cwd, &[], "skills");
    let agent = Agent {
        client: Box::new(ScopedHookModel),
        fallback: None,
        tools: vec![
            files.skill_tool(),
            Box::new(SharedTool::from(Box::new(bash.clone()) as Box<dyn Tool>)),
        ],
        system: String::new(),
        system_update: Default::default(),
        file_instructions: None,
        cx: ToolContext { cwd: cwd.into() },
        additional_directories: Vec::new(),
        max_turns: 3,
        retry: runtime::retry(),
    };
    let observer = QuietAgent::new(None, None, false, tasks, None)
        .with_profile_hooks(profile.as_object().unwrap().clone())
        .with_skill_shell(SkillShellRuntime {
            bash: Some(bash),
            ..SkillShellRuntime::default()
        });
    let outcome = sdk_hooks::with_tool_hooks(
        root_hooks,
        run_child(
            &agent,
            "Check the fixture.",
            (Some("child-id"), "reviewer"),
            (Vec::new(), None),
            observer,
            None,
        ),
    )
    .await
    .unwrap();
    assert_eq!(outcome.final_text, "Child finished.");
    let input = |name| {
        let bytes = fs::read(cwd.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    assert_eq!(input("session-pre.json")["agent_type"], "reviewer");
    assert_eq!(input("child-pre.json")["agent_id"], "child-id");
    let skill_shell = input("child-skill-shell.json");
    assert_eq!(skill_shell["hook_event_name"], "PreSkillShellCommand");
    assert_eq!(skill_shell["agent_id"], "child-id");
    assert_eq!(skill_shell["tool_input"]["command"], "touch skill-command");
    let stop = input("child-stop.json");
    assert_eq!(stop["hook_event_name"], "SubagentStop");
    assert_eq!(stop["last_assistant_message"], "Child finished.");
    assert!(!cwd.join("parent-pre.json").exists());
    assert!(!cwd.join("ran-command").exists());
    assert!(!cwd.join("skill-command").exists());
}
