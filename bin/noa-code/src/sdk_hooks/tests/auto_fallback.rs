use super::*;

async fn answer_auto_test_prompt(
    wire: &mut crate::mcp::sdk::Wire,
    command: &str,
    reason: &str,
    answer: Value,
) {
    let outbound = tokio::time::timeout(Duration::from_secs(2), wire.outbound()).await;
    let Ok(Some(Outbound::Request { request, reply, .. })) = outbound else {
        panic!("expected an Auto mode permission prompt for {command}");
    };
    assert_eq!(request["subtype"], "can_use_tool");
    assert_eq!(request["tool_name"], "Bash");
    assert_eq!(request["input"]["command"], command);
    assert!(
        request["decision_reason"]
            .as_str()
            .unwrap()
            .contains(reason)
    );
    reply.send(Ok(answer)).unwrap();
}

#[tokio::test]
async fn auto_mode_prompts_after_three_classifier_blocks_and_resumes_after_host_approval() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(
        workspace.path(),
        [
            (CLASSIFIER_DENY, StopReason::EndTurn),
            ("refused", StopReason::Refusal(None)),
            (CLASSIFIER_DENY, StopReason::EndTurn),
            (CLASSIFIER_DENY, StopReason::EndTurn),
            (CLASSIFIER_ALLOW, StopReason::EndTurn),
        ],
    );
    let (host, mut wire) = crate::mcp::sdk::channel();
    hooks.session.host = Some(host);
    hooks.session.permission_host = true;
    assert!(
        run_auto_test_shell(&hooks, "one", "printf first")
            .await
            .is_error
    );
    assert_eq!(
        run_auto_test_shell(&hooks, "preapproved", "printf preapproved")
            .await
            .content,
        "exit: 0\npreapproved"
    );
    assert!(
        run_auto_test_shell(&hooks, "refusal", "printf refused")
            .await
            .is_error
    );
    assert!(
        run_auto_test_shell(&hooks, "two", "printf second")
            .await
            .is_error
    );
    let (denied, ()) = tokio::join!(
        run_auto_test_shell(&hooks, "three", "printf third"),
        answer_auto_test_prompt(
            &mut wire,
            "printf third",
            "3 consecutive",
            json!({"behavior":"deny","message":"Rejected by the host"})
        )
    );
    assert!(denied.is_error);
    assert_eq!(denied.content, "Rejected by the host");
    let (approved, ()) = tokio::join!(
        run_auto_test_shell(&hooks, "four", "printf fourth"),
        answer_auto_test_prompt(
            &mut wire,
            "printf fourth",
            "Auto mode is paused",
            json!({"behavior":"allow"})
        )
    );
    assert_eq!(approved.content, "exit: 0\nfourth");
    assert_eq!(
        run_auto_test_shell(&hooks, "five", "printf fifth")
            .await
            .content,
        "exit: 0\nfifth"
    );
}

#[tokio::test]
async fn auto_mode_timeout_records_the_block_and_the_next_prompt_waits_for_approval() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(
        workspace.path(),
        [
            (CLASSIFIER_DENY, StopReason::EndTurn),
            (CLASSIFIER_DENY, StopReason::EndTurn),
            (CLASSIFIER_DENY, StopReason::EndTurn),
            (CLASSIFIER_ALLOW, StopReason::EndTurn),
        ],
    );
    let mut settings = crate::settings::Settings::default();
    settings.directories = hooks.directories.clone();
    hooks.session.session_id = settings.directories.ensure_hook_session().unwrap();
    hooks.session.permissions = hooks
        .session
        .permissions
        .clone()
        .with_auto_mode(&settings, None);
    hooks.session.print = false;
    hooks.session.approval_terminal = true;
    hooks.session.approve = |request| match request {
        ApprovalRequest::TimedTool {
            target,
            timed_out,
            countdown: ApprovalCountdown::AutoReview,
        } => {
            assert!(target.contains("printf third"));
            timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
            false
        }
        ApprovalRequest::Tool { target, .. } => {
            assert!(target.contains("printf fourth"));
            true
        }
        _ => panic!("expected a tool approval"),
    };
    for (id, command) in [
        ("one", "printf first"),
        ("two", "printf second"),
        ("three", "printf third"),
    ] {
        let output = run_auto_test_shell(&hooks, id, command).await;
        assert!(output.is_error);
        assert!(output.content.contains("Fixture requires review"));
    }
    let (_, recent) = hooks.session.permissions.recent_auto_denials().unwrap();
    assert_eq!(recent.len(), 3);
    assert_eq!(recent[0].tool_use_id, "three");
    assert_eq!(
        run_auto_test_shell(&hooks, "four", "printf fourth")
            .await
            .content,
        "exit: 0\nfourth"
    );
    assert_eq!(
        run_auto_test_shell(&hooks, "five", "printf fifth")
            .await
            .content,
        "exit: 0\nfifth"
    );
}

#[tokio::test]
async fn auto_mode_prompts_after_twenty_nonconsecutive_blocks_and_resets_the_total() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(
        workspace.path(),
        std::iter::repeat_n(
            [
                (CLASSIFIER_DENY, StopReason::EndTurn),
                (CLASSIFIER_ALLOW, StopReason::EndTurn),
            ],
            19,
        )
        .flatten()
        .chain(std::iter::repeat_n(
            (CLASSIFIER_DENY, StopReason::EndTurn),
            2,
        )),
    );
    let (host, mut wire) = crate::mcp::sdk::channel();
    hooks.session.host = Some(host);
    hooks.session.permission_host = true;
    for call in 0..19 {
        assert!(
            run_auto_test_shell(&hooks, &format!("denied-{call}"), "printf denied")
                .await
                .is_error
        );
        assert_eq!(
            run_auto_test_shell(&hooks, &format!("allowed-{call}"), "printf allowed")
                .await
                .content,
            "exit: 0\nallowed"
        );
    }
    let (approved, ()) = tokio::join!(
        run_auto_test_shell(&hooks, "twenty", "printf twenty"),
        answer_auto_test_prompt(
            &mut wire,
            "printf twenty",
            "20 classifier blocks",
            json!({"behavior":"allow"})
        )
    );
    assert_eq!(approved.content, "exit: 0\ntwenty");
    assert!(
        run_auto_test_shell(&hooks, "new-total", "printf denied")
            .await
            .is_error
    );
}

#[tokio::test]
async fn auto_mode_context_overflow_prompts_for_only_the_current_call() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(
        workspace.path(),
        [
            ("", StopReason::ContextExceeded),
            (CLASSIFIER_DENY, StopReason::EndTurn),
        ],
    );
    let (host, mut wire) = crate::mcp::sdk::channel();
    hooks.session.host = Some(host);
    hooks.session.permission_host = true;
    let (approved, ()) = tokio::join!(
        run_auto_test_shell(&hooks, "overflow", "printf overflow"),
        answer_auto_test_prompt(
            &mut wire,
            "printf overflow",
            "context window",
            json!({"behavior":"allow"})
        )
    );
    assert_eq!(approved.content, "exit: 0\noverflow");
    assert!(
        run_auto_test_shell(&hooks, "denied", "printf denied")
            .await
            .is_error
    );
}

struct ClassifierCompactionFixture {
    agent: Agent,
    terminal: crate::runtime::Terminal,
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    reviews: Arc<Mutex<Vec<Vec<Message>>>>,
}

fn classifier_compaction_fixture(
    cwd: &Path,
    summary_stop: StopReason,
    review_stop: StopReason,
    retry_command: &str,
) -> ClassifierCompactionFixture {
    let mut hooks = auto_test_session(cwd, []);
    hooks.session.auto_compaction = true;
    let reviews = Arc::new(Mutex::new(Vec::new()));
    let reply = |text: &str, stop| Response {
        blocks: vec![Block::Text(text.into())],
        stop,
        cached_input_tokens: None,
    };
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(VecDeque::from([
                reply(CLASSIFIER_ALLOW, StopReason::EndTurn),
                reply("", StopReason::ContextExceeded),
                reply(CLASSIFIER_ALLOW, review_stop),
            ])),
            requests: reviews.clone(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    let requests = Arc::new(Mutex::new(Vec::new()));
    let call = |id: &str, command: &str| Response {
        blocks: vec![Block::ToolCall {
            id: id.into(),
            name: "bash".into(),
            input: json!({"command":command}),
        }],
        stop: StopReason::ToolUse,
        cached_input_tokens: None,
    };
    let agent = Agent {
        client: Box::new(HookTestClient {
            replies: Mutex::new(VecDeque::from([
                call("earlier", "printf earlier"),
                call("overflow", "printf x >> run-count"),
                reply("Earlier tool work was summarized.", summary_stop),
                call("retry", retry_command),
                reply("Finished after a fresh review.", StopReason::EndTurn),
            ])),
            requests: requests.clone(),
        }),
        fallback: None,
        tools: noa_code_tools::default_tools_with_permissions(
            PermissionMode::WorkspaceWrite,
            |_| false,
            ProtectedPaths::default(),
            hooks.session.rules.clone(),
        ),
        system: String::new(),
        system_update: Arc::default(),
        file_instructions: None,
        cx: ToolContext { cwd: cwd.into() },
        additional_directories: Vec::new(),
        max_turns: 6,
        retry: Retry::new(|duration| Box::pin(tokio::time::sleep(duration))),
    };
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.tool_hooks = Some(hooks);
    ClassifierCompactionFixture {
        agent,
        terminal,
        requests,
        reviews,
    }
}

#[tokio::test]
async fn auto_mode_context_overflow_compacts_before_the_model_can_reissue_the_denied_call() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let path = cwd.join("transcript.jsonl");
    let ClassifierCompactionFixture {
        agent,
        mut terminal,
        requests,
        reviews,
    } = classifier_compaction_fixture(
        cwd,
        StopReason::EndTurn,
        StopReason::EndTurn,
        "printf x >> run-count",
    );
    let config = noa_code_agent::SessionConfig {
        cwd: cwd.into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "medium".into(),
        permissions: "auto".into(),
        compaction: true,
        system: String::new(),
        agent: None,
    };
    let mut journal = noa_code_agent::Session::save(&path, config, &[], None)
        .unwrap()
        .into_journal();
    let prefix = std::fs::read(&path).unwrap();
    let outcome = agent
        .run_from(
            Some("Print a count marker once."),
            Vec::new(),
            None,
            &mut terminal,
            Some(&mut journal),
        )
        .await
        .unwrap();
    assert_eq!(outcome.final_text, "Finished after a fresh review.");
    assert_eq!(std::fs::read_to_string(cwd.join("run-count")).unwrap(), "x");
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    assert!(noa_code_agent::response_text(&requests[2][0].blocks).contains("printf earlier"));
    let [task, summary, invocation, rejection] = requests[3].as_slice() else {
        panic!("the next request must retain the user prompt and failed tool exchange");
    };
    assert_eq!(task, &requests[0][0]);
    assert!(
        noa_code_agent::response_text(&summary.blocks)
            .contains("Earlier tool work was summarized.")
    );
    assert!(matches!(&invocation.blocks[0], Block::ToolCall { id, .. } if id == "overflow"));
    assert!(
        matches!(&rejection.blocks[0], Block::ToolResult { call_id, content, is_error: true, .. }
            if call_id == "overflow" && content.contains("was not reviewed and did not run"))
    );
    let reviews = reviews.lock().unwrap();
    assert_eq!(reviews.len(), 3);
    let last = noa_code_agent::response_text(&reviews[2][0].blocks);
    let review: Value = serde_json::from_str(&last).unwrap();
    assert_eq!(
        review["context"]["history"][0]["user"],
        noa_code_agent::response_text(&task.blocks)
    );
    assert!(
        review["context"]["history"][1]["compacted_history"]
            .as_str()
            .unwrap()
            .contains("Earlier tool work was summarized.")
    );
    drop(journal);
    assert!(std::fs::read(&path).unwrap().starts_with(&prefix));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.messages, outcome.messages);
    let summary = saved.context.compaction.unwrap();
    assert_eq!(summary.summary(), "Earlier tool work was summarized.");
    assert_eq!(summary.message_count(), 2);
}

#[tokio::test]
async fn auto_mode_failed_classifier_compaction_allows_manual_approval_on_the_next_overflow() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let ClassifierCompactionFixture {
        agent,
        mut terminal,
        requests,
        ..
    } = classifier_compaction_fixture(
        cwd,
        StopReason::MaxTokens,
        StopReason::ContextExceeded,
        "printf y >> run-count",
    );
    let (host, mut wire) = crate::mcp::sdk::channel();
    let hooks = terminal.tool_hooks.as_mut().unwrap();
    hooks.session.host = Some(host);
    hooks.session.permission_host = true;
    let mut journal = noa_code_agent::SessionJournal::default();
    let (outcome, ()) = tokio::join!(
        agent.run_from(
            Some("Print a count marker once."),
            Vec::new(),
            None,
            &mut terminal,
            Some(&mut journal)
        ),
        answer_auto_test_prompt(
            &mut wire,
            "printf y >> run-count",
            "context window",
            json!({"behavior":"allow"}),
        )
    );
    assert_eq!(outcome.unwrap().stop, StopReason::EndTurn);
    assert_eq!(std::fs::read_to_string(cwd.join("run-count")).unwrap(), "y");
    assert_eq!(requests.lock().unwrap().len(), 5);
    assert!(journal.compaction().is_none());
}

#[tokio::test]
async fn auto_mode_headless_denials_do_not_open_a_prompt_after_the_threshold() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(
        workspace.path(),
        std::iter::repeat_n((CLASSIFIER_DENY, StopReason::EndTurn), 4),
    );
    let (host, _wire) = crate::mcp::sdk::channel();
    hooks.session.host = Some(host);
    for id in ["one", "two", "three", "four"] {
        let output = run_auto_test_shell(&hooks, id, "printf denied").await;
        assert!(output.is_error);
        assert!(output.content.contains("Fixture requires review"));
    }
}

#[tokio::test]
async fn permission_prompts_none_keeps_auto_mode_classifier_decisions() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let mut hooks = auto_test_session(
        workspace.path(),
        [
            (CLASSIFIER_ALLOW, StopReason::EndTurn),
            (CLASSIFIER_DENY, StopReason::EndTurn),
        ],
    );
    let (host, _wire) = crate::mcp::sdk::channel();
    hooks.session.host = Some(host);
    hooks.session.deny_unanswered_permissions = true;
    let allowed = run_auto_test_shell(&hooks, "allowed", "printf approved").await;
    assert_eq!(allowed.content, "exit: 0\napproved");
    let denied = run_auto_test_shell(&hooks, "denied", "printf denied").await;
    assert!(denied.is_error);
    assert!(denied.content.contains("Fixture requires review"));
}
