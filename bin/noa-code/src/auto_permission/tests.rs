use std::path::PathBuf;

use noa_code_agent::InstructionSources;
use noa_code_core::{
    Block, Message, ModelClient, ModelError, Request, Response, StopReason, ToolSpec,
};
use serde_json::{Value, json};

use super::command::{critique_input, critique_rules};
use super::denials::Denials;
use super::*;
use crate::settings::Settings;

#[test]
fn auto_mode_setup_offer_counts_denials_even_after_approval_and_only_shows_once() {
    let mut denials = Denials::default();
    let action = ReviewedAction {
        cwd: PathBuf::from("/workspace"),
        tool: ToolSpec {
            name: "Bash".into(),
            description: String::new(),
            input_schema: json!({}),
        },
        input: json!({"command":"printf fixture"}),
        server: None,
    };
    denials.record("session", "one", "Bash", "fixture", action.clone());
    denials.record("session", "two", "Bash", "fixture", action.clone());
    assert!(!denials.take_setup_offer("session"));
    let first = denials.entries("session")[1].number;
    assert!(denials.approve("session", first));
    denials.record("session", "three", "Bash", "fixture", action.clone());
    assert!(!denials.take_setup_offer("another session"));
    assert!(denials.take_setup_offer("session"));
    assert!(!denials.take_setup_offer("session"));
    denials.clear();
    denials.record("session", "four", "Bash", "fixture", action);
    assert!(!denials.take_setup_offer("session"));
}

struct CritiqueModel;

#[noa_code_core::async_trait]
impl ModelClient for CritiqueModel {
    async fn send(
        &self,
        request: &Request<'_>,
        _: &mut (dyn for<'a> FnMut(&'a str) + Send),
    ) -> Result<Response, ModelError> {
        assert!(request.tools.is_empty());
        let [Message { blocks, .. }] = request.messages else {
            panic!("expected one critique input");
        };
        let [Block::Text(input)] = blocks.as_slice() else {
            panic!("expected a JSON critique input");
        };
        let input: Value = serde_json::from_str(input).unwrap();
        assert_eq!(
            input["custom_rules"],
            json!([
                {"source":"Personal","rules":{"allow":["Run the integration suite in the sandbox"]}},
                {"source":"Invocation","rules":{"hard_deny":["Block publishing artifacts"]}},
                {"source":"Managed","rules":{"environment":["Staging repository fixture"]}}
            ])
        );
        assert_eq!(
            input["effective_rules"]["hard_deny"],
            json!(["Block publishing artifacts"])
        );
        assert!(input["built_in_rules"]["environment"].is_array());
        Ok(Response {
            blocks: vec![Block::Text(
                "Name the integration command and sandbox directory.".into(),
            )],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        })
    }
}

#[tokio::test]
async fn auto_mode_critique_reviews_only_trusted_rules_and_returns_the_feedback() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    let managed = cwd.join("managed");
    let project = cwd.join(".claude");
    for path in [&user, &managed, &project] {
        std::fs::create_dir(path).unwrap();
    }
    for (path, content) in [
        (
            user.join("settings.json"),
            r#"{"autoMode":{"allow":["$defaults","Run the integration suite in the sandbox"],"classifyAllShell":true}}"#,
        ),
        (
            project.join("settings.json"),
            r#"{"autoMode":{"allow":["Project rule"]}}"#,
        ),
        (
            managed.join("managed-settings.json"),
            r#"{"autoMode":{"environment":["Staging repository fixture"]}}"#,
        ),
    ] {
        std::fs::write(path, content).unwrap();
    }
    let flag = crate::settings::read_override(
        r#"{"autoMode":{"hard_deny":["Block publishing artifacts"]}}"#.as_ref(),
    )
    .unwrap();
    let settings = Settings::load_with_managed(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        Some(flag),
        &managed,
    )
    .unwrap();
    let input = critique_input(&settings).unwrap();
    let feedback = critique_rules(&CritiqueModel, &input).await.unwrap();
    assert_eq!(
        feedback,
        "Name the integration command and sandbox directory."
    );
}
