use super::*;

#[test]
fn a_refusal_switch_moves_the_working_session_to_the_fallback_model() {
    let root = noa_code_tools::tempdir().unwrap();
    let settings = Settings::default();
    let controls = Controls::new(&settings, None, None, None);
    let api = Api::new("fixture".into(), "not a URL".into());
    let config = SessionConfig {
        cwd: root.path().into(),
        provider: "anthropic".into(),
        model: "claude-opus-5-5".into(),
        effort: "high".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let terminal = crate::runtime::Terminal::new(false, false, true, None);
    let mut working = Working::new(
        &controls,
        (Backend::Anthropic, &api),
        &config,
        &SessionJournal::default(),
        (
            terminal.request_models.clone(),
            terminal.queued_request_models.clone(),
        ),
        terminal.model_cache.clone(),
    );
    working.switch_after_refusal("claude-opus-4-8").unwrap();
    assert_eq!(
        terminal
            .request_models()
            .unwrap()
            .client
            .selected_for_request()
            .unwrap()
            .0,
        "claude-opus-4-8"
    );
    let selected = working.finish();
    assert_eq!(selected.model, "claude-opus-4-8");
    assert_eq!(selected.effort, "high");
}

#[tokio::test]
async fn ultrathink_ends_at_the_next_user_message() {
    let root = noa_code_tools::tempdir().unwrap();
    let settings = Settings::default();
    let controls = Controls::new(&settings, None, None, None);
    let api = Api::new("fixture".into(), "not a URL".into());
    let config = SessionConfig {
        cwd: root.path().into(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    let mut working = Working::new(
        &controls,
        (Backend::Anthropic, &api),
        &config,
        &SessionJournal::default(),
        (
            terminal.request_models.clone(),
            terminal.queued_request_models.clone(),
        ),
        terminal.model_cache.clone(),
    )
    .with_turn_effort(Some("xhigh"));
    assert_eq!(working.pending_turn_effort(), Some(("xhigh".into(), false)));
    assert_eq!(working.selection().1, "medium");
    working.use_sdk_selection("claude-haiku-5-5", "low");
    assert_eq!(working.pending_turn_effort(), Some(("xhigh".into(), false)));
    let active = terminal.request_models().unwrap();
    let pending = terminal
        .queued_request_models
        .read()
        .unwrap()
        .as_ref()
        .unwrap()
        .requests
        .clone();
    assert_eq!(
        active.client.selected_for_request().unwrap().0,
        "claude-haiku-5-5"
    );
    terminal.on_queued_message(&noa_code_core::Message {
        role: noa_code_core::Role::User,
        blocks: vec![noa_code_core::Block::Text("next message".into())],
    });
    assert!(!Arc::ptr_eq(&active, &terminal.request_models().unwrap()));
    assert!(Arc::ptr_eq(&pending, &terminal.request_models().unwrap()));
    assert!(working.pending_turn_effort().is_none());
    assert_eq!(working.selection().1, "low");
    assert_eq!(working.finish().effort, "low");
    assert!(terminal.request_models().is_none());
}

#[test]
fn ultrathink_respects_model_provider_and_effort_limits() {
    let root = noa_code_tools::tempdir().unwrap();
    let cwd = root.path();
    let config = SessionConfig {
        cwd: cwd.to_owned(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    for (model, settings, expected) in [
        ("claude-sonnet-5-5", json!({}), Some("xhigh")),
        ("claude-opus-4-7", json!({}), None),
        (
            "claude-sonnet-5-5",
            json!({"maxEffortLevel":"medium"}),
            None,
        ),
        (
            "claude-sonnet-5-5",
            json!({"env":{"CLAUDE_CODE_EFFORT_LEVEL":"low"}}),
            None,
        ),
        (
            "claude-sonnet-5-5",
            json!({"env":{"ANTHROPIC_BASE_URL":"https://gateway.example.invalid"}}),
            None,
        ),
    ] {
        let mut settings = settings.as_object().unwrap().clone();
        settings
            .entry("env")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .unwrap()
            .entry("ANTHROPIC_BASE_URL")
            .or_insert_with(|| json!("https://api.anthropic.com"));
        let settings = Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::default(),
            Some(("inline".into(), settings)),
            &cwd.join("managed"),
        )
        .unwrap();
        let controls = Controls::new(&settings, None, None, None);
        let config = SessionConfig {
            model: model.into(),
            ..config.clone()
        };
        assert_eq!(
            controls.ultrathink_effort(Backend::Anthropic, &config),
            expected
        );
    }
}

#[tokio::test]
async fn working_model_picker_clears_ultrathink_even_when_the_session_effort_is_unchanged() {
    let root = noa_code_tools::tempdir().unwrap();
    let settings = Settings::default();
    let controls = Controls::new(&settings, None, None, None);
    let api = Api::new("fixture".into(), "not a URL".into());
    let config = SessionConfig {
        cwd: root.path().into(),
        provider: "anthropic".into(),
        model: "sonnet".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let path = root.path().join("session.jsonl");
    let mut journal = noa_code_agent::Session::create(&path, config.clone())
        .unwrap()
        .into_journal();
    let text = "Compare the options. ultrathink";
    journal.set_next_task(Some(noa_code_agent::TaskInput {
        text: text.into(),
        findings: None,
        handoff: None,
        checkpoint: None,
        message_uuid: None,
        turn_effort: Some("xhigh".into()),
        invoked_skills: Vec::new(),
    }));
    noa_code_agent::MessageLog::append(
        &mut journal,
        &noa_code_core::Message {
            role: noa_code_core::Role::User,
            blocks: vec![noa_code_core::Block::Text(text.into())],
        },
        None,
    )
    .unwrap();
    let terminal = crate::runtime::Terminal::new(false, false, true, None);
    let mut working = Working::new(
        &controls,
        (Backend::Anthropic, &api),
        &config,
        &journal,
        (
            terminal.request_models.clone(),
            terminal.queued_request_models.clone(),
        ),
        terminal.model_cache.clone(),
    )
    .with_turn_effort(Some("xhigh"));
    working
        .command(Command::ModelChoice(&tui::SettingChoice {
            value: "sonnet".into(),
            save: false,
            effort: Some("medium".into()),
        }))
        .await
        .unwrap();
    assert_eq!(working.selection().1, "medium");
    assert!(terminal.queued_request_models.read().unwrap().is_none());
    assert_eq!(journal.turn_effort(), None);
    assert_eq!(working.finish().effort, "medium");
    drop(journal);
    assert_eq!(
        noa_code_agent::Session::read(&path)
            .unwrap()
            .context
            .turn_effort,
        None
    );
}

#[tokio::test]
async fn working_skill_effort_survives_a_live_picker_selection() {
    let root = noa_code_tools::tempdir().unwrap();
    let settings = Settings::default();
    let controls = Controls::new(&settings, None, None, None);
    let api = Api::new("fixture".into(), "not a URL".into());
    let config = SessionConfig {
        cwd: root.path().into(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    let journal = SessionJournal::default();
    let mut working = Working::new(
        &controls,
        (Backend::Anthropic, &api),
        &config,
        &journal,
        (
            terminal.request_models.clone(),
            terminal.queued_request_models.clone(),
        ),
        terminal.model_cache.clone(),
    );
    let task_model = working.clone();
    task_model.apply_skill_effort("medium");
    working
        .command(Command::ModelChoice(&tui::SettingChoice {
            value: "haiku".into(),
            save: false,
            effort: Some("low".into()),
        }))
        .await
        .unwrap();
    assert_eq!(task_model.selection(), ("haiku".into(), "low".into()));
    assert_eq!(
        task_model.pending_turn_effort(),
        Some(("medium".into(), true))
    );
    assert_eq!(journal.turn_effort().as_deref(), Some("medium"));
    assert_eq!(
        terminal
            .request_models()
            .unwrap()
            .client
            .selected_for_request()
            .unwrap()
            .0,
        "claude-haiku-5-5"
    );
    terminal.on_queued_message(&noa_code_core::Message {
        role: noa_code_core::Role::User,
        blocks: vec![noa_code_core::Block::Text("next message".into())],
    });
    assert!(task_model.pending_turn_effort().is_none());
    assert_eq!(working.finish().effort, "low");
}

#[test]
fn working_slash_skill_restores_the_session_model_on_queued_input() {
    let root = noa_code_tools::tempdir().unwrap();
    let settings = Settings::default();
    let controls = Controls::new(&settings, None, None, None);
    let api = Api::new("fixture".into(), "http://127.0.0.1:9".into());
    let config = SessionConfig {
        cwd: root.path().into(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    let working = Working::new(
        &controls,
        (Backend::Anthropic, &api),
        &config,
        &SessionJournal::default(),
        (
            terminal.request_models.clone(),
            terminal.queued_request_models.clone(),
        ),
        terminal.model_cache.clone(),
    );
    for mode in [ClaudePermissionMode::Plan, ClaudePermissionMode::Auto] {
        settings.permissions.set_mode(Some(mode)).unwrap();
        working.use_skill_model(["claude-opus-4-6"]);
        assert!(terminal.request_models().is_none());
    }
    settings.permissions.set_mode(None).unwrap();
    working.use_skill_model(["inherit"]);
    assert!(terminal.request_models().is_none());
    working.use_skill_model(["claude-opus-4-6"]);
    let active = |terminal: &crate::runtime::Terminal| {
        terminal
            .request_models()
            .unwrap()
            .client
            .selected_for_request()
            .unwrap()
            .0
            .to_owned()
    };
    assert_eq!(active(&terminal), "claude-opus-4-6");
    assert_eq!(working.skill_effort_value(Some("xhigh"), None), "high");
    terminal.on_queued_message(&noa_code_core::Message {
        role: noa_code_core::Role::User,
        blocks: vec![noa_code_core::Block::Text("Next task.".into())],
    });
    assert_eq!(active(&terminal), "claude-sonnet-5-5");
    assert_eq!(working.skill_effort_value(Some("xhigh"), None), "xhigh");
    assert_eq!(working.finish().model, config.model);
}

#[tokio::test]
async fn working_model_switches_immediately_and_effort_waits_for_a_message() {
    let root = noa_code_tools::tempdir().unwrap();
    let settings = Settings::default();
    let mut controls = Controls::new(&settings, None, None, Some(root.path()));
    let api = Api::new("fixture".into(), "not a URL".into());
    let config = SessionConfig {
        cwd: root.path().into(),
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "high".into(),
        permissions: "default".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let subagent_model = Arc::new(RwLock::new((config.model.clone(), config.effort.clone())));
    controls.subagent_model = Some(subagent_model.clone());
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    let journal = SessionJournal::default();
    let mut working = Working::new(
        &controls,
        (Backend::Anthropic, &api),
        &config,
        &journal,
        (
            terminal.request_models.clone(),
            terminal.queued_request_models.clone(),
        ),
        terminal.model_cache.clone(),
    );
    working.command(Command::Effort("low")).await.unwrap();
    assert!(terminal.request_models().is_none());
    assert_eq!(working.pending_turn_effort(), Some(("high".into(), false)));
    assert_eq!(working.selection().1, "low");
    assert_eq!(journal.turn_effort().as_deref(), Some("high"));

    working.command(Command::Model("haiku")).await.unwrap();
    let active = terminal.request_models().unwrap();
    let pending = terminal
        .queued_request_models
        .read()
        .unwrap()
        .as_ref()
        .unwrap()
        .requests
        .clone();
    assert_eq!(
        active.client.selected_for_request().unwrap().0,
        "claude-haiku-5-5"
    );
    assert_eq!(active.model_version, 1);
    assert_eq!(pending.model_version, 1);
    assert!(!Arc::ptr_eq(&active, &pending));
    assert_eq!(working.pending_turn_effort(), Some(("high".into(), false)));
    assert_eq!(subagent_model.read().unwrap().1, "high");

    terminal.on_queued_message(&noa_code_core::Message {
        role: noa_code_core::Role::User,
        blocks: vec![noa_code_core::Block::Text("next message".into())],
    });
    assert!(Arc::ptr_eq(&terminal.request_models().unwrap(), &pending));
    assert!(terminal.queued_request_models.read().unwrap().is_none());
    assert_eq!(subagent_model.read().unwrap().1, "low");
    let selected = working.finish();
    assert_eq!(selected.effort, "low");
    assert_eq!(selected.model, "haiku");
    assert!(terminal.request_models().is_none());
}
