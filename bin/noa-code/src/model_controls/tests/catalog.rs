use super::*;

#[test]
fn pinned_model_picker_labels_follow_the_gateway_and_family() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let sonnet = "us.anthropic.claude-sonnet-4-5-20250929-v1:0";
    let mut layer = json!({
        "availableModels": ["claude-opus-4-7", sonnet, "studio", "claude-fable-5-2"],
        "modelOverrides": {"claude-fable-5-2": "deployment-fable"},
        "env": {
            "ANTHROPIC_BASE_URL": "https://gateway.example.test",
            "ANTHROPIC_DEFAULT_OPUS_MODEL": "claude-opus-4-7",
            "ANTHROPIC_DEFAULT_SONNET_MODEL": sonnet,
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "studio",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME": "Studio Haiku",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL_DESCRIPTION": "Gateway deployment",
            "ANTHROPIC_DEFAULT_FABLE_MODEL": "deployment-fable"
        }
    });
    let load = |layer: &Value| {
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(("{}".into(), layer.as_object().unwrap().clone())),
            &cwd.join("managed"),
        )
        .unwrap()
    };
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "studio".into(),
        effort: "medium".into(),
    };
    let settings = load(&layer);
    let controls = Controls::new(&settings, None, None, None);
    let picker = controls.model_picker(&current);
    assert_eq!(
        settings.model().unwrap().as_deref(),
        Some("claude-opus-4-7")
    );
    assert_eq!(picker.details["opus"].0, "Opus 4.7");
    assert_eq!(
        picker.details["sonnet"],
        (
            "Sonnet 4.5".into(),
            Some(format!("Custom Sonnet model ({sonnet})"))
        )
    );
    assert_eq!(picker.details["fable"].0, "Fable 5.2");
    assert_eq!(
        picker.details["haiku"],
        ("Studio Haiku".into(), Some("Gateway deployment".into()))
    );
    assert_eq!(picker.options[picker.selected].0, "haiku");
    assert!(
        !picker
            .options
            .iter()
            .any(|(model, _)| model == sonnet || model == "studio" || model == "claude-fable-5-2")
    );
    assert_eq!(
        controls
            .resolve_model(Backend::Anthropic, "studio")
            .unwrap(),
        "studio"
    );
    assert_eq!(
        settings.request_model(Backend::Anthropic, "haiku", false),
        "studio"
    );
    let fable = SelectedModel {
        backend: current.backend,
        model: "claude-fable-5-2".into(),
        effort: current.effort.clone(),
    };
    let picker = controls.model_picker(&fable);
    assert_eq!(picker.options[picker.selected].0, "fable");

    layer["env"]["ANTHROPIC_BASE_URL"] = json!("https://API.ANTHROPIC.COM./v1");
    let settings = load(&layer);
    let picker = Controls::new(&settings, None, None, None).model_picker(&current);
    assert!(!picker.details.contains_key("haiku"));
    assert!(picker.options.iter().any(|(model, _)| model == "haiku"));
}

#[test]
fn opus_and_fable_pins_take_picker_labels_and_every_family_takes_capabilities() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let layer = json!({
        "env": {
            "ANTHROPIC_BASE_URL": "https://gateway.example.test",
            "ANTHROPIC_DEFAULT_OPUS_MODEL": "tenant-opus",
            "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME": "Tenant Opus",
            "ANTHROPIC_DEFAULT_OPUS_MODEL_DESCRIPTION": "Opus deployment",
            "ANTHROPIC_DEFAULT_OPUS_MODEL_SUPPORTED_CAPABILITIES": "effort,max_effort",
            "ANTHROPIC_DEFAULT_SONNET_MODEL": "tenant-sonnet",
            "ANTHROPIC_DEFAULT_SONNET_MODEL_SUPPORTED_CAPABILITIES": "thinking",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL": "tenant-haiku",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL_SUPPORTED_CAPABILITIES": "effort",
            "ANTHROPIC_DEFAULT_FABLE_MODEL": "tenant-fable",
            "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME": "Tenant Fable",
            "ANTHROPIC_DEFAULT_FABLE_MODEL_DESCRIPTION": "Fable deployment",
            "ANTHROPIC_DEFAULT_FABLE_MODEL_SUPPORTED_CAPABILITIES": "adaptive_thinking,xhigh_effort"
        }
    });
    let settings = Settings::load_with_managed(
        cwd,
        None,
        InstructionSources::ALL,
        Some(("{}".into(), layer.as_object().unwrap().clone())),
        &cwd.join("managed"),
    )
    .unwrap();
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "tenant-opus".into(),
        effort: "medium".into(),
    };
    let picker = Controls::new(&settings, None, None, None).model_picker(&current);
    assert_eq!(
        picker.details["opus"],
        ("Tenant Opus".into(), Some("Opus deployment".into()))
    );
    assert_eq!(
        picker.details["fable"],
        ("Tenant Fable".into(), Some("Fable deployment".into()))
    );
    for (model, capabilities) in [
        ("tenant-opus", "effort,max_effort"),
        ("tenant-sonnet", "thinking"),
        ("tenant-haiku", "effort"),
        ("tenant-fable", "adaptive_thinking,xhigh_effort"),
    ] {
        assert_eq!(
            settings
                .model_behavior(model)
                .supported_capabilities
                .as_deref(),
            Some(capabilities),
            "{model}"
        );
    }
    let fable = settings.model_behavior("tenant-fable");
    assert_eq!(fable.supports("effort"), Some(false));
    assert_eq!(fable.supports("adaptive_thinking"), Some(true));
}

#[test]
fn gateway_model_choices_apply_allowlists_deduplication_and_replacement() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let managed = cwd.join("policy");
    std::fs::create_dir(&managed).unwrap();
    let mut layer = json!({
        "availableModels": ["claude-sonnet-5-5", "gateway/anthropic.preview"]
    });
    let file = managed.join("managed-settings.json");
    let discovered = || {
        [
            ("claude-sonnet-5-5", "Duplicate alias"),
            ("gateway/anthropic.preview", "Preview"),
            ("claude-denied-fixture", "Denied"),
        ]
        .into_iter()
        .map(|(id, label)| GatewayModel {
            id: id.into(),
            display_name: Some(label.into()),
            description: None,
        })
        .collect()
    };
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "claude-opus-5-5".into(),
        effort: "medium".into(),
    };
    let load =
        || Settings::load_with_managed(cwd, None, InstructionSources::ALL, None, &managed).unwrap();
    std::fs::write(&file, layer.to_string()).unwrap();
    let settings = load();
    let mut controls = Controls::new(&settings, None, None, None);
    controls.set_gateway_models(discovered());
    let picker = controls.model_picker(&current);
    assert!(picker.options.iter().any(|(id, _)| id == "sonnet"));
    assert!(
        !picker
            .options
            .iter()
            .any(|(id, _)| id == "claude-sonnet-5-5")
    );
    assert!(
        !picker
            .options
            .iter()
            .any(|(id, _)| id == "claude-denied-fixture")
    );
    assert_eq!(
        picker.details["gateway/anthropic.preview"],
        ("Preview".into(), Some("From gateway".into()))
    );
    assert_eq!(
        controls
            .resolve_model(Backend::Anthropic, "gateway/anthropic.preview")
            .unwrap(),
        "gateway/anthropic.preview"
    );
    assert_eq!(
        controls
            .resolve_model(Backend::Anthropic, "claude-denied-fixture")
            .unwrap_err()
            .0,
        "restricted_by_org"
    );

    layer["modelPicker"] = json!({
        "replaceBuiltInOptions": true,
        "options": [{"model": "claude-sonnet-5-5", "label": "Managed Sonnet"}]
    });
    std::fs::write(&file, layer.to_string()).unwrap();
    let settings = load();
    let mut controls = Controls::new(&settings, None, None, None);
    controls.set_gateway_models(discovered());
    let picker = controls.model_picker(&current);
    assert!(picker.options.iter().any(|(id, _)| id == "default"));
    assert!(
        !picker
            .options
            .iter()
            .any(|(id, _)| id == "sonnet" || id == "gateway/anthropic.preview")
    );
    let wire = ModelPickerReply::Menu(picker).into_wire();
    let ModelPickerReply::Menu(picker) = ModelPickerReply::from_wire(&wire).unwrap() else {
        panic!("expected menu");
    };
    assert_eq!(picker.details["claude-sonnet-5-5"].0, "Managed Sonnet");
}

#[test]
fn custom_model_ids_and_referenced_capabilities_have_separate_roles() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    std::fs::create_dir(&user).unwrap();
    std::fs::write(
        user.join("settings.json"),
        json!({
            "availableModels": ["claude-opus-5-5", "gateway-model", "vendor model@preview"],
            "env": {
                "ANTHROPIC_CUSTOM_MODEL_OPTION": "vendor model@preview",
                "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME": "Vendor Preview",
                "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION": "Manual deployment",
                "ANTHROPIC_CUSTOM_MODEL_OPTION_SUPPORTED_CAPABILITIES": "thinking"
            },
            "modelPicker": {"options": [
                {"model": "gateway-model", "behavesAs": "claude-opus-4-7", "label": "Gateway Opus"},
                {"model": "vendor-restricted", "behavesAs": "claude-opus-5-5"}
            ]}
        })
        .to_string(),
    )
    .unwrap();
    let settings = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    )
    .unwrap();
    let controls = Controls::new(&settings, None, None, None);
    let current = SelectedModel {
        backend: Backend::Anthropic,
        model: "claude-opus-5-5".into(),
        effort: "medium".into(),
    };
    let picker = controls.model_picker(&current);
    assert_eq!(
        picker.details["vendor model@preview"],
        ("Vendor Preview".into(), Some("Manual deployment".into()))
    );
    assert_eq!(
        picker
            .options
            .iter()
            .find(|(id, _)| id == "vendor model@preview")
            .unwrap()
            .1,
        None
    );
    assert_eq!(
        controls
            .resolve_model(Backend::Anthropic, "vendor model@preview")
            .unwrap(),
        "vendor model@preview"
    );
    assert_eq!(
        controls.effective_effort(Backend::Anthropic, "gateway-model", None, "high"),
        "xhigh"
    );
    assert_eq!(
        controls
            .resolve_model(Backend::Anthropic, "gateway-model")
            .unwrap(),
        "gateway-model"
    );
    assert_eq!(
        controls
            .resolve_model(Backend::Anthropic, "vendor-restricted")
            .unwrap_err()
            .0,
        "restricted_by_org"
    );
}
