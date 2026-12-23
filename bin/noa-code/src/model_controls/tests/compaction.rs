use super::*;

#[test]
fn percentage_overrides_preserve_the_reported_threshold_and_use_the_output_reserve() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let modern = "claude-sonnet-4-6";
    for (model, percent, extra_env, window, reported, runtime) in [
        (
            modern,
            "40",
            json!({}),
            200_000,
            167_000,
            ClientCompaction::Automatic(Some(72_000)),
        ),
        (
            modern,
            "40.5x",
            json!({}),
            200_000,
            167_000,
            ClientCompaction::Automatic(Some(72_900)),
        ),
        (
            modern,
            "0.5",
            json!({}),
            200_000,
            167_000,
            ClientCompaction::Local(900),
        ),
        (
            modern,
            "1e1",
            json!({}),
            200_000,
            167_000,
            ClientCompaction::Local(18_000),
        ),
        (
            modern,
            "95",
            json!({}),
            200_000,
            167_000,
            ClientCompaction::Automatic(Some(167_000)),
        ),
        (
            modern,
            "0x28",
            json!({}),
            200_000,
            167_000,
            ClientCompaction::Automatic(Some(167_000)),
        ),
        (
            modern,
            "40",
            json!({"CLAUDE_CODE_MAX_OUTPUT_TOKENS":"5000"}),
            200_000,
            182_000,
            ClientCompaction::Automatic(Some(78_000)),
        ),
        (
            "claude-opus-5-5",
            "40",
            json!({}),
            1_000_000,
            967_000,
            ClientCompaction::Automatic(Some(392_000)),
        ),
        (
            "tenant/tiny",
            "33",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"60103"}),
            60_103,
            27_103,
            ClientCompaction::Local(13_233),
        ),
        (
            "tenant/tiny",
            "40",
            json!({"CLAUDE_CODE_MAX_CONTEXT_TOKENS":"32000"}),
            32_000,
            -1_000,
            ClientCompaction::Local(0),
        ),
    ] {
        let mut options = json!({"env":extra_env});
        options["env"]["CLAUDE_AUTOCOMPACT_PCT_OVERRIDE"] = json!(percent);
        let settings = Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(("{}".into(), options.as_object().unwrap().clone())),
            &cwd.join("managed"),
        )
        .unwrap();
        let controls = Controls::new(&settings, None, None, None);
        assert_eq!(
            controls.context_window(Backend::Anthropic, model),
            (model.into(), window, Some(reported)),
            "{model} {options}"
        );
        assert_eq!(
            controls.compaction.client_mode(&settings, model, None),
            runtime,
            "{model} {options}"
        );
        if model == "claude-opus-5-5" {
            assert_eq!(
                controls
                    .compaction
                    .subagent_mode(&settings, model, Some(180_000)),
                ClientCompaction::Automatic(Some(64_000))
            );
        }
    }
}

#[test]
fn gateway_window_enforcement_only_changes_unrecognized_models() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let load = |env: Value| {
        let options = json!({
            "env": env,
            "modelOverrides": {"claude-sonnet-4-6": "tenant/known"}
        });
        Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(("{}".into(), options.as_object().unwrap().clone())),
            &cwd.join("managed"),
        )
        .unwrap()
    };
    let settings = load(json!({
        "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT": "1",
        "CLAUDE_CODE_MAX_CONTEXT_TOKENS": "250000"
    }));
    let controls = Controls::new(&settings, None, None, None).with_auto_compaction(None, true);
    for model in ["tenant/studio", "claude-sonnet-latest", "tenant/studio[1m]"] {
        assert!(controls.compact_only_on_overflow(Backend::Anthropic, model));
        assert!(!controls.compact_only_on_overflow(Backend::Openai, model));
        assert_eq!(
            controls.compaction.client_mode(&settings, model, None),
            ClientCompaction::OnOverflow
        );
        assert_eq!(
            controls.compaction.subagent_mode(&settings, model, None),
            ClientCompaction::OnOverflow
        );
    }
    for model in [
        "tenant/known",
        "claude-sonnet-4-6",
        "tenant/claude-sonnet-4-6-preview",
        "CLAUDE-SONNET-4-6",
    ] {
        assert!(!controls.compact_only_on_overflow(Backend::Anthropic, model));
        assert_eq!(
            controls.compaction.client_mode(&settings, model, None),
            ClientCompaction::Automatic(Some(167_000))
        );
    }
    let no_compaction = load(json!({
        "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT": "1",
        "DISABLE_AUTO_COMPACT": "1"
    }));
    assert_eq!(
        controls
            .compaction
            .client_mode(&no_compaction, "tenant/studio", None),
        ClientCompaction::Off
    );
    let controls = controls.with_auto_compaction(Some(CompactionWindow::Tokens(200_000)), true);
    assert!(!controls.compact_only_on_overflow(Backend::Anthropic, "tenant/studio"));
    assert_eq!(
        controls
            .compaction
            .client_mode(&settings, "tenant/studio", None),
        ClientCompaction::Automatic(Some(167_000))
    );
    assert_eq!(
        controls
            .compaction
            .subagent_mode(&settings, "claude-sonnet-latest", Some(150_000)),
        ClientCompaction::Automatic(Some(117_000))
    );
    let overridden = load(json!({
        "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT": "1",
        "CLAUDE_CODE_MAX_CONTEXT_TOKENS": "350000",
        "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "250000"
    }));
    assert_eq!(
        controls
            .compaction
            .client_mode(&overridden, "tenant/studio", None),
        ClientCompaction::Automatic(Some(217_000))
    );
}
