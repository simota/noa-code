use super::*;

fn write_mcp_agent(cwd: &Path, names: &[&str]) {
    let entries: Vec<_> = names
        .iter()
        .map(|name| json!({(*name):{"command":"sh","args":[cwd.join("mcp.sh"),name]}}))
        .collect();
    fs::write(
        cwd.join(".claude/agents/reviewer.md"),
        format!(
            "---\nname: reviewer\ndescription: Review\nmcpServers: {}\n---\nReview.",
            json!(entries)
        ),
    )
    .unwrap();
}

async fn mcp_subagent_fixture(cwd: &Path) -> Delegator {
    fs::create_dir_all(cwd.join(".claude/agents")).unwrap();
    fs::create_dir(cwd.join(".git")).unwrap();
    fs::write(cwd.join("mcp.sh"), mcp::PROFILE_MCP_FIXTURE).unwrap();
    write_mcp_agent(cwd, &["private"]);
    let trust = cwd.join("trust.json");
    fs::write(
        &trust,
        json!({"projects":{cwd.to_str().unwrap():{"hasTrustDialogAccepted":true}}}).to_string(),
    )
    .unwrap();
    let mut delegator = revival_delegator(cwd, &trust, json!({}));
    delegator.interactive = false;
    delegator.mcp = Some(
        mcp::Catalog::default()
            .connect(
                cwd,
                &delegator.settings.permissions,
                PermissionMode::Full,
                &Selection::defaults(),
                &delegator.settings.mcp,
                (|_| true, |_| true),
            )
            .await,
    );
    delegator
}

#[tokio::test]
async fn a_saved_subagent_reopens_only_its_original_mcp_servers_with_current_trust() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    let delegator = mcp_subagent_fixture(&cwd).await;
    let parent = delegator.mcp.clone().unwrap();
    let followups = Followups::default();
    let store = Store::new(cwd.join("subagents"), "parent");
    *followups.directory.lock().unwrap() = Some(store.clone());
    let mut tools = Vec::new();
    delegator.attach(&mut tools, Vec::new(), Some(followups));
    let cx = ToolContext { cwd: cwd.clone() };
    let launch = tools
        .iter()
        .find(|tool| tool.spec().name == "Agent")
        .unwrap();
    let output = launch
        .run(
            json!({
                "description":"Review using this server",
                "subagent_type":"reviewer",
                "name":"local-review",
                "prompt":"First request."
            }),
            &cx,
        )
        .await;
    assert!(
        output.content.contains("cannot build request"),
        "{}",
        output.content
    );
    assert!(parent.model_tools().is_empty());
    let [saved]: [SavedAgent; 1] = store
        .matching("local-review", &[])
        .unwrap()
        .try_into()
        .ok()
        .unwrap();
    let binding = saved.mcp.unwrap();
    assert_eq!(binding.servers, ["private".to_owned()].into());
    assert_eq!(binding.tools, ["mcp__private__lookup".to_owned()].into());
    let path = store.transcript(&saved.id);
    let messages = SessionResume::open(&path)
        .unwrap()
        .snapshot()
        .messages
        .clone();
    let started = cwd.join("started");
    assert_eq!(fs::read_to_string(&started).unwrap(), "private\n");

    write_mcp_agent(&cwd, &["private", "extra"]);
    let send = tools
        .iter()
        .find(|tool| tool.spec().name == "SendMessage")
        .unwrap();
    let response = send
        .run(json!({"to":saved.id,"message":"Follow-up request."}), &cx)
        .await;
    assert!(
        response.content.contains("cannot build request"),
        "{}",
        response.content
    );
    assert_eq!(fs::read_to_string(&started).unwrap(), "private\nprivate\n");
    let session = SessionResume::open(&path).unwrap();
    let resumed = &session.snapshot().messages;
    assert_eq!(&resumed[..messages.len()], &messages);
    assert!(
        resumed[messages.len()..]
            .iter()
            .flat_map(|message| &message.blocks)
            .any(|block| {
                matches!(block, Block::Text(text) if text.contains("Follow-up request."))
            })
    );
    drop(session);

    fs::write(cwd.join("trust.json"), "{}").unwrap();
    let response = send
        .run(
            json!({"to":"local-review","message":"After trust changed."}),
            &cx,
        )
        .await;
    assert!(
        response.content.contains("cannot build request"),
        "{}",
        response.content
    );
    assert_eq!(fs::read_to_string(started).unwrap(), "private\nprivate\n");
}

#[tokio::test]
async fn an_in_memory_subagent_calls_its_scoped_mcp_tool_again_on_followup() {
    let area = noa_code_tools::tempdir().unwrap();
    let cwd = area.path().canonicalize().unwrap();
    let delegator = mcp_subagent_fixture(&cwd).await;
    let profiles = delegator.refresh_profiles();
    let mut conversation = ChildConversation {
        kind: "reviewer".into(),
        name: Some("memory-review".into()),
        description: "Memory review".into(),
        parent_tool_use_id: None,
        agent: file_tools_agent(&cwd, "claude-opus-4-6"),
        skill_model: None,
        children: None,
        worktree: None,
        mcp: McpProfile::new(
            &profiles["reviewer"],
            ["private".to_owned()].into(),
            ["mcp__private__lookup".to_owned()].into(),
        ),
        plan: false,
        messages: Vec::new(),
        stop: None,
        read_state: ReadState::default(),
        user_stopped: false,
    };
    let id = random_session_id().unwrap();
    for _ in 0..2 {
        let output = conversation
            .followup(
                &id,
                &json!({"tool":"mcp__private__lookup","input":{}}).to_string(),
                &delegator,
                None,
                None,
            )
            .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(
            output.content.contains("scoped result"),
            "{}",
            output.content
        );
        assert!(
            !conversation
                .agent
                .tools
                .iter()
                .any(|tool| tool.spec().name == "mcp__private__lookup")
        );
    }
    assert_eq!(
        fs::read_to_string(cwd.join("started")).unwrap(),
        "private\nprivate\n"
    );
}
