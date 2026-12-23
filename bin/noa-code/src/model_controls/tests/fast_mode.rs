use super::*;

#[test]
fn fast_mode_handoff_keeps_the_paused_turn_speed_and_expires_the_cooldown() {
    let settings = Settings::default();
    let source = Controls::new(&settings, None, None, None);
    let provider = Backend::Anthropic;
    let model = "claude-opus-5-5";
    source.begin_fast_mode_turn(provider, model, None);
    source.apply_sdk_fast_mode(Some(true));
    source
        .fast_cooldown
        .pause_until(Instant::now() + Duration::from_secs(60));
    let record = source.fast_mode_handoff().record();
    let now = SystemTime::now();

    let worker = Controls::new(&settings, None, None, None);
    let state = FastModeHandoff::from_record(&record).unwrap();
    let resumed = worker.restore_fast_mode(state, now);
    worker.begin_fast_mode_turn(provider, model, resumed);
    assert!(worker.running_fast_preference() == FastPreference::Off);
    assert!(worker.fast_mode_for(provider, model));
    let mut frame = json!({});
    worker
        .fast_mode_status(provider)
        .write_to(&mut frame, model, false);
    assert_eq!(frame["fast_mode_state"], "cooldown");

    let worker = Controls::new(&settings, None, None, None);
    let state = FastModeHandoff::from_record(&record).unwrap();
    worker.restore_fast_mode(state, now + Duration::from_secs(120));
    worker.begin_fast_mode_turn(provider, model, None);
    assert!(worker.running_fast_preference().applies(provider, model));
    let mut frame = json!({});
    worker
        .fast_mode_status(provider)
        .write_to(&mut frame, model, true);
    assert_eq!(frame["fast_mode_state"], "on");
}

#[tokio::test]
async fn sdk_fast_changes_take_effect_on_the_next_turn() {
    let settings = Settings::default();
    let controls = Controls::new(&settings, None, None, None).with_fast_mode(true);
    let mut model = "claude-opus-5-5".to_owned();
    let mut effort = "medium".to_owned();
    let patch = |enabled| {
        json!({
            "subtype":"apply_flag_settings","settings":{"fastMode":enabled}
        })
    };
    let mut apply = async |enabled| {
        controls
            .select_sdk_model(
                (Backend::Anthropic, &mut model, &mut effort),
                &patch(enabled),
                None,
                |_, _| unreachable!("the fast flag does not select a model"),
            )
            .await
            .unwrap_or_else(|error| panic!("{}", error.message));
    };
    let model = "claude-opus-5-5";
    let status = controls.fast_mode_status(Backend::Anthropic);
    let mut reported = json!({});

    controls.begin_fast_mode_turn(Backend::Anthropic, model, None);
    apply(true).await;
    assert!(controls.running_fast_preference() == FastPreference::Off);
    status.write_to(&mut reported, model, true);
    assert_eq!(reported["fast_mode_state"], "off");

    controls.begin_fast_mode_turn(Backend::Anthropic, model, None);
    assert!(
        controls
            .running_fast_preference()
            .applies(Backend::Anthropic, model)
    );
    status.write_to(&mut reported, model, true);
    assert_eq!(reported["fast_mode_state"], "on");

    apply(false).await;
    assert!(
        controls
            .running_fast_preference()
            .applies(Backend::Anthropic, model)
    );
    status.write_to(&mut reported, model, true);
    assert_eq!(reported["fast_mode_state"], "off");
    assert_eq!(reported["fast_mode_disabled_reason"], "sdk_opt_in_required");
    controls.begin_fast_mode_turn(Backend::Anthropic, model, None);
    assert!(controls.running_fast_preference() == FastPreference::Off);
}

#[tokio::test]
async fn working_fast_switches_model_without_changing_the_current_turn_speed() {
    let root = noa_code_tools::tempdir().unwrap();
    Settings::save_fast_mode(root.path(), true, false).unwrap();
    let settings = Settings::load_with_managed(
        root.path(),
        Some(root.path()),
        InstructionSources {
            user: true,
            ..InstructionSources::default()
        },
        None,
        &root.path().join("managed"),
    )
    .unwrap();
    let controls = Controls::new(&settings, None, None, Some(root.path())).with_fast_mode(false);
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

    assert_eq!(
        working.command(Command::Fast("on")).await.unwrap(),
        "Fast mode ON · Switched to claude-opus-5-5"
    );
    let active = terminal.request_models().unwrap();
    assert_eq!(
        active.client.selected_for_request().unwrap().0,
        "claude-opus-5-5"
    );
    assert!(
        !working
            .turn_fast
            .applies(Backend::Anthropic, "claude-opus-5-5")
    );
    let next = working.finish();
    assert!(controls.fast_mode_for(Backend::Anthropic, &next.model));
    assert_eq!(next.model, "claude-opus-5-5");
    assert!(terminal.request_models().is_none());
}
