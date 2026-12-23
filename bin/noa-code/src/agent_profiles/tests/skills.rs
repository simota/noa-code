use super::*;

#[tokio::test]
async fn subagent_usage_has_the_same_attribution_in_its_own_and_parent_journals() {
    struct MeteredReply;

    #[noa_code_core::async_trait]
    impl ModelClient for MeteredReply {
        async fn send(
            &self,
            _: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<noa_code_core::Response, ModelError> {
            Ok(noa_code_core::Response {
                blocks: vec![Block::Text("Review complete.".into())],
                stop: StopReason::EndTurn,
                cached_input_tokens: Some(50),
            })
        }
    }

    let workspace = noa_code_tools::tempdir().unwrap();
    let agent = Agent {
        client: Box::new(MeteredReply),
        fallback: None,
        tools: Vec::new(),
        system: String::new(),
        system_update: Default::default(),
        file_instructions: None,
        cx: ToolContext {
            cwd: workspace.path().to_path_buf(),
        },
        additional_directories: Vec::new(),
        max_turns: 2,
        retry: noa_code_agent::Retry::new(|_| Box::pin(async {})),
    };
    let parent = SessionJournal::default();
    let mut child = SessionJournal::default();
    let mut observer = QuietAgent::new(None, None, false, Default::default(), None);
    observer.loaded_usage_skills = vec!["review-checklist".into()];
    SESSION_USAGE
        .scope(
            Some(parent.usage_recorder()),
            run_child(
                &agent,
                "Review this change",
                (Some("usage-child"), "toolbox:auditor"),
                (Vec::new(), None),
                observer,
                Some(&mut child),
            ),
        )
        .await
        .unwrap();

    let forwarded = parent.recorded_usage();
    let recorded = child.recorded_usage();
    assert_eq!(forwarded.as_ref(), recorded.as_ref());
    let extensions = recorded[0]
        .activity
        .as_ref()
        .unwrap()
        .extensions
        .as_ref()
        .unwrap();
    assert_eq!(extensions.subagent.as_deref(), Some("toolbox:auditor"));
    assert_eq!(extensions.skills, ["review-checklist".into()].into());
    assert_eq!(extensions.plugins, ["toolbox".into()].into());
}

#[tokio::test]
async fn subagent_skill_shell_respects_live_tool_availability_and_worktree() {
    use noa_code_core::Response;

    struct EchoSkill(&'static str);

    #[noa_code_core::async_trait]
    impl ModelClient for EchoSkill {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            let (block, stop) = if request.messages.len() == 1 {
                (
                    Block::ToolCall {
                        id: "skill-call".into(),
                        name: "Skill".into(),
                        input: json!({"skill":self.0}),
                    },
                    StopReason::ToolUse,
                )
            } else {
                let [Block::ToolResult { content, .. }] =
                    request.messages.last().unwrap().blocks.as_slice()
                else {
                    panic!("expected skill result");
                };
                (Block::Text(content.clone()), StopReason::EndTurn)
            };
            Ok(Response {
                blocks: vec![block],
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let area = noa_code_tools::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let paths = WorktreePaths {
        origin: root.join("origin"),
        root: root.join("checkout"),
    };
    fs::create_dir(&paths.origin).unwrap();
    for (name, command) in [
        ("inspect-path", "printf '%s' \"$PWD\" > shell-cwd"),
        ("outside-check", "printf escape > ../escaped"),
    ] {
        let directory = paths.root.join(".claude/skills").join(name);
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("SKILL.md"),
            format!("---\ndescription: Fixture\nallowed-tools: Bash\n---\n!`{command}`\n"),
        )
        .unwrap();
    }
    let delegator = revival_delegator(&paths.origin, &root, json!({}));
    let files = ContextFiles::new(&paths.root, &[], "skills");
    let mut agent = file_tools_agent(&paths.root, "claude-sonnet-5-5");
    agent.max_turns = 3;
    let shell = delegator.skill_shell(Some(&paths));
    for (skill, available, expected) in [
        (
            "inspect-path",
            false,
            "Permission to use Bash has been denied",
        ),
        ("inspect-path", true, "(Bash completed with no output)"),
        ("outside-check", true, "Shell command failed"),
    ] {
        let bash = shell.bash.as_ref().unwrap().clone();
        let tool =
            SharedTool::from(Box::new(bash) as Box<dyn Tool>).available_when(move || available);
        agent.tools = vec![files.skill_tool(), Box::new(tool)];
        agent.client = Box::new(EchoSkill(skill));
        let outcome = run_child(
            &agent,
            "Invoke the requested fixture.",
            (None, "fixture"),
            (Vec::new(), None),
            QuietAgent::new(None, None, false, Default::default(), None)
                .with_skill_shell(shell.clone()),
            None,
        )
        .await
        .unwrap();
        assert!(
            outcome.final_text.contains(expected),
            "{}",
            outcome.final_text
        );
        if !available {
            assert!(!paths.root.join("shell-cwd").exists());
        }
    }
    assert_eq!(
        fs::read_to_string(paths.root.join("shell-cwd")).unwrap(),
        paths.root.to_str().unwrap()
    );
    assert!(!root.join("escaped").exists());
}

#[tokio::test]
async fn subagent_skill_effort_changes_its_turn_and_resets_for_followup() {
    use noa_code_core::Response;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture {
        model: ChildSkillModel,
        calls: Arc<AtomicUsize>,
    }

    #[noa_code_core::async_trait]
    impl ModelClient for Fixture {
        async fn send(
            &self,
            request: &Request<'_>,
            _: &mut (dyn for<'t> FnMut(&'t str) + Send),
        ) -> Result<Response, ModelError> {
            let step = self.calls.fetch_add(1, Ordering::Relaxed);
            let expected = if step == 1 { "xhigh" } else { "medium" };
            assert_eq!(self.model.expand_effort(None, None), expected);
            let inherited = SKILL_EFFORT.with(|source| source.as_ref().unwrap()());
            assert_eq!(inherited.as_deref(), (step == 1).then_some("xhigh"));
            let (blocks, stop) = match step {
                0 => (
                    vec![Block::ToolCall {
                        id: "choose-skill".into(),
                        name: "Skill".into(),
                        input: json!({"skill":"review-fixture"}),
                    }],
                    StopReason::ToolUse,
                ),
                1 => {
                    assert!(matches!(
                        request.messages.last().unwrap().blocks.as_slice(),
                        [Block::ToolResult { content, is_error: false, .. }]
                            if content.contains("Review at xhigh.")
                                && content.contains("child shell effort=xhigh")
                    ));
                    (vec![Block::Text("Reviewed.".into())], StopReason::EndTurn)
                }
                2 => (
                    vec![Block::Text("Followed up.".into())],
                    StopReason::EndTurn,
                ),
                _ => panic!("unexpected model request"),
            };
            Ok(Response {
                blocks,
                stop,
                cached_input_tokens: None,
            })
        }
    }

    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    let skill = cwd.join(".claude/skills/review-fixture");
    fs::create_dir_all(&skill).unwrap();
    fs::write(
        skill.join("SKILL.md"),
        concat!(
            "---\ndescription: Review a fixture\neffort: xhigh\nallowed-tools: Bash(printf *)\n---\n",
            "Review at ${CLAUDE_EFFORT}.\n",
            "!`printf 'child shell effort=%s' '${CLAUDE_EFFORT}'`\n",
        ),
    )
    .unwrap();
    let files = ContextFiles::new(&cwd, &[], "skills");
    let model = ChildSkillModel::new(
        Backend::Anthropic,
        &settings::Settings::default(),
        "claude-sonnet-5-5".into(),
        "medium".into(),
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let mut agent = file_tools_agent(&cwd, &model.model);
    agent.max_turns = 4;
    agent.client = Box::new(Fixture {
        model: model.clone(),
        calls: calls.clone(),
    });
    let bash = noa_code_tools::Bash::new(
        PermissionMode::WorkspaceWrite,
        |_| true,
        ProtectedPaths::default(),
    );
    agent.tools = vec![
        files.skill_tool(),
        Box::new(SharedTool::from(Box::new(bash.clone()) as Box<dyn Tool>)),
    ];
    let observe = || {
        QuietAgent::new(None, None, false, Default::default(), None)
            .with_skill_model(Some(model.clone()))
            .with_skill_shell(SkillShellRuntime {
                bash: Some(bash.clone()),
                ..SkillShellRuntime::default()
            })
    };
    let mut journal = SessionJournal::default();
    let first = run_child(
        &agent,
        "Review the fixture.",
        (None, "fixture"),
        (Vec::new(), None),
        observe(),
        Some(&mut journal),
    )
    .await
    .unwrap();
    assert_eq!(first.final_text, "Reviewed.");
    assert_eq!(journal.turn_effort().as_deref(), Some("xhigh"));
    let second = run_child(
        &agent,
        "Follow up.",
        (None, "fixture"),
        (first.messages, Some(first.stop)),
        observe(),
        Some(&mut journal),
    )
    .await
    .unwrap();
    assert_eq!(second.final_text, "Followed up.");
    assert_eq!(journal.turn_effort(), None);
    assert_eq!(calls.load(Ordering::Relaxed), 3);
}

#[test]
fn fork_skill_effort_uses_the_model_that_answered() {
    let skill_model = ChildSkillModel::new(
        Backend::Anthropic,
        &settings::Settings::default(),
        "claude-sonnet-5-5".into(),
        "medium".into(),
    );
    let effort = skill_model.turn_effort();
    assert_eq!(effort("claude-sonnet-5-5", "medium"), None);
    assert_eq!(skill_model.expand_effort(Some("xhigh"), None), "xhigh");
    skill_model.use_effort(Some("xhigh"));
    assert_eq!(effort("claude-sonnet-4-6", "low").as_deref(), Some("high"));
    assert_eq!(skill_model.expand_effort(None, None), "high");
    assert_eq!(
        effort("claude-sonnet-5-5", "medium").as_deref(),
        Some("xhigh")
    );
    assert_eq!(skill_model.expand_effort(None, None), "xhigh");
    skill_model.use_effort(None);
    assert_eq!(effort("claude-sonnet-4-6", "low"), None);
    assert_eq!(skill_model.expand_effort(None, None), "low");
}
