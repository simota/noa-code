use super::*;

#[test]
fn env_precedence_matches_official_code_mode_rules() {
    assert_eq!(
        resolve_request(&CodeModeEnvSources::default(), None),
        CodeModeRequest::Off
    );
    assert_eq!(
        resolve_request(&CodeModeEnvSources::default(), Some("1")),
        CodeModeRequest::Requested
    );
    assert_eq!(
        resolve_request(
            &CodeModeEnvSources {
                user: Some("1".into()),
                ..Default::default()
            },
            Some("0")
        ),
        CodeModeRequest::Off
    );
    assert_eq!(
        resolve_request(
            &CodeModeEnvSources {
                flag: Some("0".into()),
                user: Some("1".into()),
                ..Default::default()
            },
            Some("1")
        ),
        CodeModeRequest::Off
    );
    assert_eq!(
        resolve_request(
            &CodeModeEnvSources {
                managed: Some("0".into()),
                user: Some("1".into()),
                ..Default::default()
            },
            Some("1")
        ),
        CodeModeRequest::BlockedByOrg
    );
    assert_eq!(
        resolve_request(
            &CodeModeEnvSources {
                managed: Some("1".into()),
                ..Default::default()
            },
            Some("1")
        ),
        CodeModeRequest::Off
    );
    assert_eq!(
        resolve_request(
            &CodeModeEnvSources {
                managed: Some("1".into()),
                user: Some("1".into()),
                ..Default::default()
            },
            None
        ),
        CodeModeRequest::Requested
    );
}

#[test]
fn model_and_resume_checks_enforce_documented_requirements() {
    assert!(supports_model("claude-opus-5-5"));
    assert!(supports_model("claude-sonnet-5-5"));
    assert!(supports_model("claude-haiku-5-5"));
    assert!(supports_model("claude-fable-5-2"));
    assert!(supports_model("claude-opus-5-5[1m]"));
    assert!(!supports_model("claude-sonnet-4-6"));
    assert!(!supports_model("claude-opus-4-7"));
    assert!(!supports_model("claude-fable-5-1"));

    assert_eq!(
        check_resume_compatibility(true, &CodeModeState::Active).unwrap(),
        CodeModeState::Active
    );
    assert!(check_resume_compatibility(true, &CodeModeState::Off).is_err());
    assert_eq!(
        check_resume_compatibility(false, &CodeModeState::Active).unwrap(),
        CodeModeState::Off
    );
}

#[test]
fn availability_matches_documented_surfaces_and_providers() {
    let selection = Selection::defaults();
    let rules = PermissionRules::default();
    let context = |interactive_terminal, backend, gateway| AvailabilityContext {
        backend,
        model: "claude-opus-5-5",
        interactive_terminal,
        background_worker: false,
        gateway,
        api_key_helper_or_custom_auth: false,
        restricted: false,
        selection: &selection,
        rules: &rules,
    };
    let evaluate = |ctx| evaluate_availability(CodeModeRequest::Requested, &ctx);
    assert_eq!(
        evaluate(context(true, Backend::Anthropic, false)),
        CodeModeState::Active
    );
    assert_eq!(
        evaluate(context(false, Backend::Anthropic, false)),
        CodeModeState::Unavailable("it only works in an interactive terminal session".into())
    );
    assert_eq!(
        evaluate(context(true, Backend::Openai, false)),
        CodeModeState::Unavailable("it only works with the Anthropic API".into())
    );
    assert_eq!(
        evaluate(context(true, Backend::Anthropic, true)),
        CodeModeState::Unavailable("it isn't offered yet through a gateway or proxy".into())
    );
    let direct = crate::providers::Api::new("key".into(), "https://api.anthropic.com".into());
    assert!(!direct.uses_llm_gateway());
    let gateway = crate::providers::Api::new("key".into(), "https://llm.example.test".into());
    assert!(gateway.uses_llm_gateway());
}

#[test]
fn first_code_mode_session_is_confirmed_once_and_remembered() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let state = workspace.path().join("state/noa-code/consents.json");
    let claude_config = workspace.path().join(".claude.json");
    std::fs::write(&claude_config, r#"{"projects":{}}"#).unwrap();
    assert!(!crate::consents::given(
        Some(&state),
        crate::consents::CODE_MODE
    ));
    let confirmed = confirm_first_session(
        CodeModeState::Active,
        crate::consents::given(Some(&state), crate::consents::CODE_MODE),
        || Ok(true),
        || crate::consents::record(&state, crate::consents::CODE_MODE),
    );
    assert_eq!(confirmed, CodeModeState::Active);
    assert!(crate::consents::given(
        Some(&state),
        crate::consents::CODE_MODE
    ));
    assert_eq!(
        std::fs::read_to_string(&claude_config).unwrap(),
        r#"{"projects":{}}"#
    );
    assert_eq!(
        confirm_first_session(
            CodeModeState::Active,
            true,
            || panic!("asked again"),
            || panic!("saved again")
        ),
        CodeModeState::Active
    );
    assert_eq!(
        confirm_first_session(CodeModeState::Active, false, || Ok(false), || Ok(())),
        CodeModeState::Off
    );
    assert_eq!(
        confirm_first_session(
            CodeModeState::Active,
            false,
            || Ok(true),
            || Err(std::io::Error::other("read-only"))
        ),
        CodeModeState::Unavailable("couldn't save your answer".into())
    );
    assert_eq!(
        confirm_first_session(
            CodeModeState::Off,
            false,
            || panic!("asked while off"),
            || Ok(())
        ),
        CodeModeState::Off
    );
}
