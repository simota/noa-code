use super::*;

#[tokio::test]
async fn background_command_bindings_are_rechecked_after_queueing_and_are_not_recalled() {
    let directory = noa_code_tools::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let skill = cwd.join(".claude/skills/disappearing/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(&skill, "Fixture skill").unwrap();
    let files = ContextFiles::new(&cwd, &[], "skills");
    assert!(files.user_skill("disappearing"));
    let frames = [
        json!({"type":"control_request","request_id":"run","request":{
            "subtype":crate::background_sessions::RUN_COMMAND_BINDING,"command":"/disappearing"
        }}),
        json!({"type":"control_request","request_id":"recall","request":{
            "subtype":crate::background_sessions::RECALL_QUEUE,"empty_editor":true
        }}),
        json!({"type":"control_request","request_id":"interrupt","request":{"subtype":"interrupt"}}),
        json!({"type":"user","message":{"role":"user","content":"typed after reload"}}),
    ];
    let wire = frames.map(|frame| frame.to_string()).join("\n");
    let mut stream = Stream::spawn(io::Cursor::new(wire), false, false)
        .unwrap()
        .with_background_approvals(Some(&cwd.join("input")));
    stream.configure_commands(
        "test",
        &files,
        true,
        true,
        MainAgent {
            catalog: Arc::new(agent_profiles::Catalog::new(
                cwd,
                None,
                false,
                Default::default(),
                false,
                false,
                Arc::new(PermissionRules::default()),
            )),
            startup_model: "default".into(),
            model_pinned: false,
            default_prompt: None,
            current: Arc::default(),
        },
    );
    let interrupt = Interrupt::default();
    let mut output = Vec::new();
    let result = stream
        .while_running(
            interrupt.until(std::future::pending::<()>()),
            &interrupt,
            &mut output,
            None,
            true,
            no_session_control,
        )
        .await;
    assert!(result.is_none());
    let response = serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .find(|value| value["response"]["request_id"] == "recall")
        .unwrap();
    assert_eq!(response["response"]["response"]["recalled"], json!([]));
    std::fs::remove_file(skill).unwrap();
    files.reload_skills();
    let input = stream
        .next_turn(&mut output, no_session_control)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(input.text, "typed after reload");
}

#[tokio::test]
async fn background_usage_refreshes_the_account_even_when_the_gateway_is_unavailable() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = noa_code_tools::tempdir().unwrap();
    let config = noa_code_agent::SessionConfig {
        cwd: directory.path().to_path_buf(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "workspace-write".into(),
        compaction: false,
        system: "Usage fixture".into(),
        agent: None,
    };
    let journal = noa_code_agent::Session::create(&directory.path().join("session"), config)
        .unwrap()
        .into_journal();
    let lookups = Arc::new(AtomicUsize::new(0));
    let mut api = crate::providers::Api::new(String::new(), "invalid endpoint".into());
    api.gateway_reader = Some(Arc::new({
        let lookups = lookups.clone();
        move || {
            lookups.fetch_add(1, Ordering::Relaxed);
            Err("fixture gateway unavailable".into())
        }
    }));
    let frames = br#"{"type":"user","message":{"role":"user","content":"/usage"}}
{"type":"control_request","request_id":"cut","request":{"subtype":"interrupt"}}
"#;
    let mut stream = Stream::spawn(io::Cursor::new(frames), false, false)
        .unwrap()
        .with_background_approvals(Some(&directory.path().join("input")));
    stream.bind_usage_report(
        Some("286715fb-4698-41e3-89ff-adede1ab2039"),
        ("anthropic", Some(&api)),
        Some(&journal),
        &crate::usage_view::Pricing::default(),
        noa_code_anthropic::CacheTtl::default(),
    );
    let interrupt = Interrupt::default();
    let mut output = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let result = stream
            .while_running(
                interrupt.until(std::future::pending::<()>()),
                &interrupt,
                &mut output,
                None,
                true,
                no_session_control,
            )
            .await;
        assert!(result.is_none());
        assert!(
            stream
                .next_turn(&mut output, no_session_control)
                .await
                .unwrap()
                .is_none()
        );
    })
    .await
    .unwrap();
    assert_eq!(lookups.load(Ordering::Relaxed), 1);
    let reports: Vec<_> = serde_json::Deserializer::from_slice(&output)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .filter(|event| event["subtype"] == crate::background_sessions::USAGE_REPORT)
        .collect();
    assert_eq!(reports.len(), 1);
    assert!(
        reports[0]["message"]
            .as_str()
            .unwrap()
            .contains("Estimated cost:")
    );
}

#[tokio::test]
async fn background_session_usage_reports_do_not_wait_for_account_limits() {
    let (release, response) = tokio::sync::oneshot::channel();
    let mut limits = Some(tokio::spawn(async move { response.await.unwrap() }));
    let mut pending = VecDeque::from([
        ("usage", tokio::spawn(async { "Session usage".to_owned() })),
        ("cost", tokio::spawn(async { "Session cost".to_owned() })),
        ("stats", tokio::spawn(async { "Local activity".to_owned() })),
    ]);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        for report in ["Session usage", "Session cost", "Local activity"] {
            let actual = next_usage_report(&mut pending, &mut limits).await.unwrap();
            assert_eq!(actual, report);
        }
        let updated = "Usage limits\nSpend limit   45% used";
        release.send(updated.to_owned()).unwrap();
        let actual = next_usage_report(&mut pending, &mut limits).await.unwrap();
        assert_eq!(actual, updated);
        assert!(next_usage_report(&mut pending, &mut limits).await.is_none());
    })
    .await
    .unwrap();
}
