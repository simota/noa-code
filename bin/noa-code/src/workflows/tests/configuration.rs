use super::*;

#[test]
fn workflow_max_concurrent_agents_uses_plain_digits_and_bounds() {
    assert_eq!(parse_max_concurrent_agents(None, 32), 16);
    assert_eq!(parse_max_concurrent_agents(None, 4), 4);
    assert_eq!(parse_max_concurrent_agents(Some("1"), 32), 1);
    assert_eq!(parse_max_concurrent_agents(Some("256"), 32), 256);
    assert_eq!(parse_max_concurrent_agents(Some("0"), 32), 16);
    assert_eq!(parse_max_concurrent_agents(Some("257"), 32), 16);
    assert_eq!(parse_max_concurrent_agents(Some(" 8"), 32), 16);
    assert_eq!(parse_max_concurrent_agents(Some("1e2"), 32), 16);
    assert_eq!(parse_max_concurrent_agents(Some("+4"), 32), 16);
}

#[test]
fn prefix_stagger_ms_defaults_to_5000_and_disables_with_zero_or_no_cache() {
    assert_eq!(
        parse_prefix_stagger_ms(None, false),
        Duration::from_millis(5_000)
    );
    assert_eq!(
        parse_prefix_stagger_ms(Some("1200"), false),
        Duration::from_millis(1_200)
    );
    assert_eq!(parse_prefix_stagger_ms(Some("0"), false), Duration::ZERO);
    assert_eq!(parse_prefix_stagger_ms(Some("5000"), true), Duration::ZERO);
}

#[test]
fn workflow_keyword_trigger_and_size_guideline_advice() {
    assert!(prompt_triggers_workflow(
        "ultracode: audit all routes",
        true,
        false
    ));
    assert!(prompt_triggers_workflow(
        "please run ULTRACODE here",
        true,
        false
    ));
    assert!(!prompt_triggers_workflow(
        "ultracode: audit all routes",
        false,
        false
    ));
    assert!(!prompt_triggers_workflow(
        "ultracode: audit all routes",
        true,
        true
    ));
    assert!(!prompt_triggers_workflow(
        "my_ultracode_helper",
        true,
        false
    ));

    assert_eq!(
        SizeGuideline::parse("unrestricted"),
        Some(SizeGuideline::Unrestricted)
    );
    assert_eq!(SizeGuideline::parse("small"), Some(SizeGuideline::Small));
    assert_eq!(SizeGuideline::parse("medium"), Some(SizeGuideline::Medium));
    assert_eq!(SizeGuideline::parse("large"), Some(SizeGuideline::Large));
    assert_eq!(SizeGuideline::parse("huge"), None);
    assert!(SizeGuideline::Unrestricted.prompt_advice().is_none());
    assert!(
        SizeGuideline::Small
            .prompt_advice()
            .unwrap()
            .contains("fewer than 5 agents")
    );
    assert!(
        SizeGuideline::Medium
            .prompt_advice()
            .unwrap()
            .contains("fewer than 10 agents")
    );
    assert!(
        SizeGuideline::Large
            .prompt_advice()
            .unwrap()
            .contains("fewer than 50 agents")
    );
}
