use super::*;

#[test]
fn extended_model_selection_keeps_the_variant_and_hides_it_when_disabled() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let mut options = json!({"availableModels": ["opus", "sonnet", "claude-sonnet-4-6"]});
    let load = |options: &Value| {
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(("{}".into(), options.as_object().unwrap().clone())),
            &cwd.join("managed"),
        )
        .unwrap()
    };
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "claude-sonnet-4-6".into(),
        effort: "medium".into(),
    };
    let settings = load(&options);
    let controls = Controls::new(&settings, None, None, None).with_auto_compaction(None, false);
    let plain = controls.resolve_model(current.backend, "sonnet").unwrap();
    let variant = controls
        .resolve_model(current.backend, "sonnet[1m]")
        .unwrap();
    assert_eq!(plain, "claude-sonnet-4-6");
    assert_eq!(variant, "claude-sonnet-4-6[1m]");
    assert_eq!(
        controls
            .resolve_model(current.backend, "claude-sonnet-4-6[1m]")
            .unwrap(),
        variant
    );
    assert_eq!(controls.context_window(current.backend, &plain).1, 200_000);
    assert_eq!(
        controls.context_window(current.backend, &variant).1,
        1_000_000
    );
    assert_eq!(
        controls.model_picker(&current).details["sonnet[1m]"].0,
        "Sonnet 4.6 (1M context)"
    );
    assert_eq!(
        controls
            .resolve_model(current.backend, "haiku[1m]")
            .unwrap_err()
            .0,
        "alias_1m_unsupported"
    );

    options["env"] = json!({"ANTHROPIC_DEFAULT_SONNET_MODEL": "claude-sonnet-4-6"});
    let settings = load(&options);
    let controls = Controls::new(&settings, None, None, None);
    assert!(
        controls
            .resolve_model(current.backend, "sonnet[1m]")
            .is_ok()
    );
    assert!(
        !controls
            .model_picker(&current)
            .options
            .iter()
            .any(|(name, _)| name == "sonnet[1m]")
    );

    options["env"]["CLAUDE_CODE_DISABLE_1M_CONTEXT"] = json!("1");
    let settings = load(&options);
    let controls = Controls::new(&settings, None, None, None).with_auto_compaction(None, false);
    assert_eq!(
        controls
            .resolve_model(current.backend, "sonnet[1m]")
            .unwrap_err()
            .0,
        "alias_1m_disabled"
    );
    assert_eq!(
        controls.context_window(current.backend, &variant).1,
        200_000
    );
    assert_eq!(
        controls
            .context_window(current.backend, "claude-opus-5-5")
            .1,
        200_000
    );
}

#[test]
fn managed_denials_hide_picker_rows_and_reject_direct_selections() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let managed = cwd.join("managed");
    std::fs::create_dir(&managed).unwrap();
    let policy = json!({
        "deniedModels": ["opus", "claude-sonnet-4-5"],
        "availableModels": ["opus", "claude-sonnet-4-5", "claude-haiku-5-5"],
        "modelPicker": {"options": [
            {"model": "claude-sonnet-4-5@20250929", "label": "Vertex Sonnet"},
            {"model": "tenant/opus", "label": "Gateway Opus"}
        ]},
        "modelOverrides": {"claude-opus-5-5": "tenant/opus"}
    });
    std::fs::write(managed.join("managed-settings.json"), policy.to_string()).unwrap();
    let settings =
        Settings::load_with_managed(cwd, None, InstructionSources::ALL, None, &managed).unwrap();
    let controls = Controls::new(&settings, None, None, None);
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "claude-haiku-5-5".into(),
        effort: "medium".into(),
    };
    let picker = controls.model_picker(&current);
    assert!(picker.options.iter().any(|(model, _)| model == "default"));
    for model in [
        "opus",
        "claude-sonnet-4-5",
        "claude-sonnet-4-5@20250929",
        "tenant/opus",
    ] {
        assert!(
            !picker.options.iter().any(|(name, _)| name == model),
            "{model}"
        );
        assert_eq!(
            controls
                .resolve_model(current.backend, model)
                .unwrap_err()
                .0,
            "restricted_by_org"
        );
    }
    assert_eq!(
        controls.resolve_model(current.backend, "default").unwrap(),
        "claude-haiku-5-5"
    );
}

#[test]
fn model_picker_retains_provider_blocked_rows_with_a_reason() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let layer = json!({
        "availableModels": ["claude-sonnet-5-5", "claude-fable-5-2"],
        "modelPicker": {
            "replaceBuiltInOptions": true,
            "options": [
                {"model": "claude-fable-5-2", "label": "Managed Fable"},
                {"model": "claude-opus-4-7", "label": "Excluded Opus"}
            ]
        },
        "modelOverrides": {"claude-fable-5-2": "tenant-fable"}
    });
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some(("{}".into(), layer.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    let api = Api::new("fixture".into(), "https://gateway.example.test".into());
    let availability = api.model_availability_source()().unwrap();
    let rejection = noa_code_core::ModelError::Http {
        status: 400,
        body: json!({"error": {
            "type": "invalid_request_error",
            "message": "In order to access this model, your organization or workspace must have data retention enabled."
        }})
        .to_string(),
        retry_after: None,
    };
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
    };
    let mut controls = Controls::new(&settings, None, None, None);
    controls.set_model_availability(&api);
    assert!(controls.resolve_model(current.backend, "fable").is_ok());
    availability.record_response("tenant-fable", Err(&rejection));
    let picker = controls.model_picker(&current);
    assert!(!picker.options.iter().any(|(name, _)| {
        name == "claude-fable-5-2" || name == "claude-opus-4-7" || name == "sonnet"
    }));
    assert_eq!(
        picker.unavailable,
        [(
            "Managed Fable".into(),
            "Requires data retention in this API workspace.".into()
        )]
    );
    assert_eq!(
        controls
            .resolve_model(current.backend, "fable")
            .unwrap_err()
            .0,
        "model_unavailable"
    );
    let mut wire = ModelPickerReply::Menu(picker).into_wire();
    let ModelPickerReply::Menu(round_trip) = ModelPickerReply::from_wire(&wire).unwrap() else {
        panic!("expected model menu");
    };
    assert_eq!(round_trip.unavailable[0].0, "Managed Fable");
    wire.as_object_mut().unwrap().remove("unavailable");
    let ModelPickerReply::Menu(legacy) = ModelPickerReply::from_wire(&wire).unwrap() else {
        panic!("expected model menu");
    };
    assert!(legacy.unavailable.is_empty());

    let not_found = noa_code_core::ModelError::Http {
        status: 404,
        body: json!({"error": {
            "type": "not_found_error",
            "message": "model: tenant-fable"
        }})
        .to_string(),
        retry_after: None,
    };
    availability.record_response("tenant-fable", Err(&not_found));
    let picker = controls.model_picker(&current);
    assert!(picker.unavailable.is_empty());
    assert!(picker.options.iter().any(|(name, _)| name == "sonnet"));
    assert!(
        !picker
            .options
            .iter()
            .any(|(name, _)| name == "claude-fable-5-2")
    );
    assert_eq!(
        controls
            .resolve_model(current.backend, "fable")
            .unwrap_err()
            .0,
        "model_not_found"
    );

    availability.record_response("tenant-fable", Ok(()));
    let picker = controls.model_picker(&current);
    assert_eq!(picker.details["claude-fable-5-2"].0, "Managed Fable");
    assert!(!picker.options.iter().any(|(name, _)| name == "sonnet"));
}

#[test]
fn flag_model_picker_replaces_user_rows_and_restores_builtins_when_filtered() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let personal = cwd.join("personal");
    std::fs::create_dir(&personal).unwrap();
    std::fs::create_dir(cwd.join(".claude")).unwrap();
    let lineup = |label| {
        json!({"modelPicker": {
            "options": [{"model": "claude-sonnet-4-6", "label": label}],
            "replaceBuiltInOptions": true
        }})
    };
    std::fs::write(
        personal.join("settings.json"),
        lineup("Personal Sonnet").to_string(),
    )
    .unwrap();
    std::fs::write(
        cwd.join(".claude/settings.json"),
        lineup("Project Sonnet").to_string(),
    )
    .unwrap();
    let load = |flag: Option<&Value>| {
        Settings::load_with_managed(
            cwd,
            Some(&personal),
            InstructionSources::ALL,
            flag.map(|value| ("{}".into(), value.as_object().unwrap().clone())),
            &cwd.join("managed"),
        )
        .unwrap()
    };
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "claude-opus-5-5".into(),
        effort: "medium".into(),
    };
    let settings = load(None);
    let picker = Controls::new(&settings, None, None, None).model_picker(&current);
    assert_eq!(picker.details["claude-sonnet-4-6"].0, "Personal Sonnet");

    let mut flag = lineup("Session Sonnet");
    let settings = load(Some(&flag));
    let picker = Controls::new(&settings, None, None, None).model_picker(&current);
    assert_eq!(picker.details["claude-sonnet-4-6"].0, "Session Sonnet");
    assert!(!picker.options.iter().any(|(model, _)| model == "haiku"));

    flag["availableModels"] = json!(["claude-opus-5-5", "claude-haiku-5-5"]);
    let settings = load(Some(&flag));
    let picker = Controls::new(&settings, None, None, None).model_picker(&current);
    assert!(!picker.details.contains_key("claude-sonnet-4-6"));
    assert!(picker.options.iter().any(|(model, _)| model == "haiku"));
}

#[test]
fn the_model_picker_marks_the_current_row_and_names_what_each_alias_runs() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    let controls = Controls::new(&settings, None, None, None);
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "claude-sonnet-5-5".into(),
        effort: "medium".into(),
    };
    let picker = controls.model_picker(&current);
    assert_eq!(picker.options[picker.current.unwrap()].0, "sonnet");
    assert_eq!(picker.notes["sonnet"], "Sonnet 5.5");
    assert_eq!(picker.notes["default"], "Opus 5.5");
    assert_eq!(
        picker.notes["opusplan"],
        "Opus 5.5 in plan mode, Sonnet 5.5 otherwise"
    );
    assert!(!picker.notes.contains_key("claude-sonnet-5-5"));
    let wire = ModelPickerReply::Menu(picker).into_wire();
    let ModelPickerReply::Menu(round_trip) = ModelPickerReply::from_wire(&wire).unwrap() else {
        panic!("expected a menu");
    };
    assert_eq!(round_trip.current, Some(3));
    assert_eq!(round_trip.notes["sonnet"], "Sonnet 5.5");
}
