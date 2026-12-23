use std::collections::BTreeMap;

use noa_code_agent::InstructionSources;
use serde_json::{Value, json};

use super::*;

fn names(backend: Backend, environment: &[(&str, &str)]) -> Result<Vec<&'static str>, String> {
    let environment: BTreeMap<_, _> = environment.iter().copied().collect();
    session_providers(backend, |key| {
        environment.get(key).map(|value| (*value).to_owned())
    })
    .map(|providers| {
        providers
            .into_iter()
            .map(|provider| provider.name)
            .collect()
    })
}

#[test]
fn session_providers_name_the_documented_provider_ids() {
    assert_eq!(names(Backend::Anthropic, &[]).unwrap(), ["anthropic"]);
    assert_eq!(
        names(
            Backend::Anthropic,
            &[("ANTHROPIC_BASE_URL", "https://api.anthropic.com")]
        )
        .unwrap(),
        ["anthropic"]
    );
    assert_eq!(
        names(
            Backend::Anthropic,
            &[("ANTHROPIC_BASE_URL", "https://llm.example.invalid")]
        )
        .unwrap(),
        ["customEndpoint"]
    );
    assert_eq!(
        names(Backend::Anthropic, &[("CLAUDE_CODE_USE_BEDROCK", "1")]).unwrap(),
        ["bedrock"]
    );
    assert_eq!(
        names(
            Backend::Anthropic,
            &[
                ("CLAUDE_CODE_USE_BEDROCK", "1"),
                ("CLAUDE_CODE_USE_MANTLE", "1")
            ]
        )
        .unwrap(),
        ["bedrock", "mantle"]
    );
    assert_eq!(
        names(
            Backend::Anthropic,
            &[
                ("CLAUDE_CODE_USE_VERTEX", "true"),
                (
                    "ANTHROPIC_VERTEX_BASE_URL",
                    "https://vertex.example.invalid"
                )
            ]
        )
        .unwrap(),
        ["vertex", "customEndpoint"]
    );
    assert!(names(Backend::Openai, &[]).is_err());
}

#[test]
fn managed_allowed_providers_refuse_unlisted_and_unpinned_providers() {
    let fixture = noa_code_tools::tempdir().unwrap();
    let cwd = fixture.path();
    let managed = cwd.join("managed");
    std::fs::create_dir(&managed).unwrap();
    let check = |policy: Value, session: Value| {
        std::fs::write(managed.join("managed-settings.json"), policy.to_string()).unwrap();
        let flag = json!({"env":session}).to_string();
        let settings = Settings::load_with_managed(
            cwd,
            None,
            InstructionSources::ALL,
            Some(crate::settings::read_override(flag.as_ref()).unwrap()),
            &managed,
        )
        .unwrap();
        check_allowed_providers(Backend::Anthropic, &settings)
    };
    let gateway = json!({"ANTHROPIC_BASE_URL":"https://llm.example.invalid"});
    let bedrock = json!({"CLAUDE_CODE_USE_BEDROCK":"1"});
    assert!(check(json!({}), bedrock.clone()).is_ok());
    assert!(check(json!({"allowedProviders":["bedrock"]}), bedrock.clone()).is_ok());
    let refused = check(json!({"allowedProviders":["vertex"]}), bedrock.clone()).unwrap_err();
    assert!(refused.contains("CLAUDE_CODE_USE_BEDROCK"), "{refused}");
    assert!(
        check(
            json!({"allowedProviders":["vertex", "unknown"]}),
            bedrock.clone()
        )
        .is_err()
    );
    assert!(check(json!({"allowedProviders":["unknown"]}), bedrock).is_err());
    assert!(check(json!({"allowedProviders":[]}), json!({})).is_err());
    assert!(
        check(
            json!({"allowedProviders":["customEndpoint"]}),
            gateway.clone()
        )
        .is_err()
    );
    assert!(
        check(
            json!({"allowedProviders":["customEndpoint"],"env":gateway.clone()}),
            gateway.clone()
        )
        .is_ok()
    );
    assert!(check(json!({"allowedProviders":["anthropic"]}), gateway).is_err());
}
