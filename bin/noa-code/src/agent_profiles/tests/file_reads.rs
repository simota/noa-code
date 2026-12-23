use super::*;

#[tokio::test]
async fn subagent_tool_calls_cannot_reuse_the_parent_launch_approval() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let rules = Arc::new(PermissionRules::default());
    rules.set_mode(Some(ClaudePermissionMode::Auto)).unwrap();
    let mut agent = file_tools_agent(cwd, "claude-sonnet-4-6");
    agent.tools = vec![Box::new(Delegate::new(
        "Inspect a fixture".into(),
        true,
        false,
        move |task: DelegatedTask, _| {
            let rules = rules.clone();
            Box::pin(async move {
                match rules
                    .authorize_agent_launch(&task.agent, |_| false, &task.permission_input())
                    .await
                {
                    Ok(_) => ToolOutput::ok("Unexpected launch"),
                    Err(error) => error,
                }
            }) as Delegation
        },
    ))];
    let action =
        json!({"tool":"Agent","input":{"description":"Fixture","prompt":"Read a fixture."}});
    let outcome = noa_code_tools::with_permission_prompt(
        |_, _, _| Box::pin(async { Ok(None) }),
        noa_code_tools::hooks::with_tool_approval(
            "Agent".into(),
            run_child(
                &agent,
                &action.to_string(),
                (Some("child"), "fixture"),
                (Vec::new(), None),
                QuietAgent::new(None, None, false, Default::default(), None),
                None,
            ),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        outcome.final_text,
        "permission required by Claude Code settings"
    );
}

#[tokio::test]
async fn an_older_subagent_cannot_edit_a_file_only_the_parent_read() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    let path = cwd.join("main-view.txt");
    fs::write(&path, "original\n").unwrap();
    let metadata = fs::metadata(&path).unwrap();
    let parent = noa_code_tools::ReadState::default();
    parent.seed(parent.generation(), path.clone(), &metadata, i64::MAX);
    let agent = file_tools_agent(&cwd, "claude-opus-4-6");
    let action =
        json!({"tool":"edit","input":{"path":"main-view.txt","old":"original","new":"changed"}});
    let outcome = noa_code_tools::with_read_state(
        Some(parent),
        run_child(
            &agent,
            &action.to_string(),
            (Some("new-child"), "fixture"),
            (Vec::new(), None),
            QuietAgent::new(None, None, false, Default::default(), None),
            None,
        ),
    )
    .await
    .unwrap();
    assert!(
        outcome.final_text.contains("File has not been read yet"),
        "{}",
        outcome.final_text
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "original\n");
}

#[tokio::test]
async fn a_saved_subagent_retains_its_read_versions_when_its_transcript_is_reopened() {
    let area = noa_code_tools::tempdir().unwrap();
    let root = area.path().canonicalize().unwrap();
    let cwd = root.join("workspace");
    fs::create_dir(&cwd).unwrap();
    let observed = cwd.join("observed.txt");
    fs::write(&observed, "original\nmore\n").unwrap();
    fs::write(cwd.join("partial.txt"), "original\nmore\n").unwrap();
    let store = Store::new(root.join("subagents"), "parent");
    let mut saved = SavedAgent {
        id: random_session_id().unwrap(),
        name: Some("reader".into()),
        teammate: false,
        ancestors: vec![],
        max_turns: 2,
        auto_compact_window: None,
        explicit_effort: None,
        policy: 0,
        worktree: None,
        mcp: None,
        revival: None,
        fork_description: None,
        parent_tool_use_id: None,
        description: None,
        user_stopped: false,
    };
    let model = "claude-opus-4-6";
    let agent = file_tools_agent(&cwd, model);
    drop(
        store
            .create(
                &saved,
                SessionConfig {
                    cwd: cwd.clone(),
                    provider: "anthropic".into(),
                    model: model.into(),
                    effort: "medium".into(),
                    permissions: "default".into(),
                    compaction: false,
                    system: String::new(),
                    agent: None,
                },
            )
            .unwrap(),
    );
    let ask = async |saved: &mut SavedAgent, action: Value| {
        let session = SessionResume::open(&store.transcript(&saved.id)).unwrap();
        let mut session = session.activate().unwrap();
        let messages = std::mem::take(&mut session.messages);
        let stop = session.stop.take();
        run_saved(
            &agent,
            saved,
            "fixture",
            Some(&action.to_string()),
            (messages, stop),
            (&store, &mut session.into_journal()),
            (
                None,
                QuietAgent::new(None, None, false, Default::default(), None),
                None,
            ),
        )
        .await
    };
    let view = ask(
        &mut saved,
        json!({"tool":"bash","input":{"command":"cat observed.txt"}}),
    )
    .await;
    assert!(view.content.contains("original\nmore"), "{}", view.content);
    let edit = |path, old, new| json!({"tool":"edit","input":{"path":path,"old":old,"new":new}});
    let result = ask(&mut saved, edit("observed.txt", "original", "updated")).await;
    assert!(
        result.content.contains("updated observed.txt"),
        "{}",
        result.content
    );
    assert_eq!(fs::read_to_string(&observed).unwrap(), "updated\nmore\n");

    fs::write(&observed, "updated\nchanged outside the agent\n").unwrap();
    let stale = ask(&mut saved, edit("observed.txt", "updated", "unwanted")).await;
    assert!(
        stale.content.contains("File changed since it was read"),
        "{}",
        stale.content
    );

    let partial = ask(
        &mut saved,
        json!({"tool":"read","input":{"path":"partial.txt","limit":1}}),
    )
    .await;
    assert!(partial.content.contains("original"), "{}", partial.content);
    let partial = ask(&mut saved, edit("partial.txt", "original", "unwanted")).await;
    assert!(
        partial.content.contains("File has not been fully read"),
        "{}",
        partial.content
    );
}

#[tokio::test]
async fn a_newer_subagent_can_edit_an_unread_file_only_if_it_can_use_read() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    for path in ["available.txt", "unavailable.txt"] {
        fs::write(cwd.join(path), "original\n").unwrap();
    }
    let mut agent = file_tools_agent(&cwd, "claude-opus-4-8");
    let edit = |path| {
        json!({"tool":"edit","input":{"path":path,"old":"original","new":"updated"}}).to_string()
    };
    let edit_available = run_child(
        &agent,
        &edit("available.txt"),
        (Some("can-read"), "fixture"),
        (vec![], None),
        QuietAgent::new(None, None, false, Default::default(), None),
        None,
    )
    .await
    .unwrap();
    assert!(
        edit_available.final_text.contains("updated available.txt"),
        "{}",
        edit_available.final_text
    );
    agent.tools.retain(|tool| tool.spec().name != "read");
    let edit_unavailable = run_child(
        &agent,
        &edit("unavailable.txt"),
        (Some("cannot-read"), "fixture"),
        (vec![], None),
        QuietAgent::new(None, None, false, Default::default(), None),
        None,
    )
    .await
    .unwrap();
    assert!(
        edit_unavailable
            .final_text
            .contains("File has not been read yet"),
        "{}",
        edit_unavailable.final_text
    );
    assert_eq!(
        fs::read_to_string(cwd.join("unavailable.txt")).unwrap(),
        "original\n"
    );
}
