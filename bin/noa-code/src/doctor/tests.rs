use std::collections::BTreeMap;

use noa_code_agent::InstructionSources;
use noa_code_core::{Block, Message, Role};
use noa_code_tools::{PermissionMode, PermissionRules, ProtectedPaths};
use serde_json::{Value, json};

use super::repair::remove_trailing_commas;
use super::*;
use crate::{mcp, settings};

#[tokio::test]
async fn doctor_report_uses_observed_hook_times_without_printing_commands() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let modules = json!({"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"sleep 0.03; printf '{}'"}]}]}});
    let mut directories = settings::DirectorySettings::default();
    directories.configure_hooks(modules.as_object().unwrap(), true, workspace.path());
    let hooks = directories.hook_catalog();
    assert_eq!(hooks.len(), 1);
    let hook = &hooks[0].hook;
    hook.command_event(workspace.path(), b"{}", "PreToolUse", Value::is_object)
        .await
        .unwrap();
    let timings = directories.hook_timings();
    assert_eq!(timings["PreToolUse"].completed, 1);
    assert!(timings["PreToolUse"].longest.as_millis() >= 20);
    let report = ExtensionUsage::default().extensions_report(
        &mcp::Connections::default(),
        &directories,
        &[],
        0,
    );
    assert!(
        report.contains("PreToolUse · 1 finished · longest"),
        "{report}"
    );
    assert!(!report.contains("sleep"), "{report}");
}

#[test]
fn doctor_syntax_repair_preserves_everything_except_trailing_commas() {
    let file =
        "{\n  \"model\": \"sonnet\",\n  \"extra\": [\"text \\\" ,] and \\\" ,}\", 42, ],\n}\n";
    let corrected =
        "{\n  \"model\": \"sonnet\",\n  \"extra\": [\"text \\\" ,] and \\\" ,}\", 42 ]\n}\n";
    assert_eq!(remove_trailing_commas(file), Some((corrected.into(), 2)));
    for malformed in [
        "{,}",
        "{\"x\":[,]}",
        "{\"x\":[1,,]}",
        "{\"x\":,}",
        "{\"x\":1,/* x */}",
    ] {
        assert!(remove_trailing_commas(malformed).is_none(), "{malformed}");
    }
    assert!(remove_trailing_commas(corrected).is_none());

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let path = cwd.join("settings.json");
    std::fs::write(&path, file).unwrap();
    let sources = InstructionSources {
        user: true,
        ..InstructionSources::default()
    };
    let plans = repairs(
        &cwd,
        Some(&cwd),
        sources,
        &PermissionRules::default(),
        PermissionMode::WorkspaceWrite,
        &ProtectedPaths::default(),
    );
    assert_eq!(plans.len(), 1);
    std::fs::write(&path, format!(" {file}")).unwrap();
    assert!(plans[0].apply().is_err());
    std::fs::write(&path, file).unwrap();
    plans[0].apply().unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), corrected);
}

#[test]
fn doctor_usage_counts_expansions_and_successful_calls() {
    let call = |id: &str, name: &str, input| Block::ToolCall {
        id: id.into(),
        name: name.into(),
        input,
    };
    let result = |id: &str, is_error| Block::ToolResult {
        call_id: id.into(),
        content: String::new(),
        parts: Vec::new(),
        is_error,
    };
    let messages = [
            Message { role: Role::User, blocks: vec![Block::Text(concat!(
                "Selected skill\n\n<selected_skill name=\"lint\">\nBody\n</selected_skill>",
                "\n\n<forked_skill_result name=\"review\" status=\"ok\">\nReview\n</forked_skill_result>",
                "\n\n<forked_skill_result name=\"unfinished\" status=\"error\">\nFailed\n</forked_skill_result>"
            ).into())] },
            Message { role: Role::Assistant, blocks: vec![
                call("one", "Skill", json!({"skill":"lint"})),
                call("two", "project_context", json!({"name":"skill:unavailable"})),
                call("three", "mcp__fixture__status", json!({})),
                call("four", "mcp__fixture__private", json!({})),
            ] },
            Message { role: Role::User, blocks: vec![result("one", false), result("two", true), result("three", false)] },
        ];
    let usage = ExtensionUsage::from_history(&messages);
    assert_eq!(usage.skills, BTreeMap::from([("lint", 2), ("review", 1)]));
    assert_eq!(
        usage.mcp_tools,
        BTreeMap::from([("mcp__fixture__status", 1)])
    );
}

#[test]
fn doctor_repair_checks_scope_and_refuses_to_overwrite_a_new_model() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let directory = cwd.join(".claude");
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("settings.json");
    std::fs::write(&path, r#"{"model":42,"outputStyle":"terse"}"#).unwrap();
    let sources = InstructionSources {
        project: true,
        ..InstructionSources::default()
    };
    let rules = PermissionRules::default();
    let default = ProtectedPaths::default();
    let protected = ProtectedPaths::new(&cwd, &[".claude".into()]);
    let propose = |mode, protected| repairs(&cwd, None, sources, &rules, mode, protected);
    assert!(propose(PermissionMode::ReadOnly, &default).is_empty());
    assert!(propose(PermissionMode::WorkspaceWrite, &protected).is_empty());

    let approved = propose(PermissionMode::WorkspaceWrite, &default);
    assert_eq!(approved.len(), 1);
    std::fs::write(&path, r#"{"model":"new-model","outputStyle":"terse"}"#).unwrap();
    assert!(approved[0].apply().is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        r#"{"model":"new-model","outputStyle":"terse"}"#
    );

    std::fs::write(&path, r#"{"model":42,"outputStyle":"terse"}"#).unwrap();
    let approved = propose(PermissionMode::WorkspaceWrite, &default);
    std::fs::write(&path, r#"{"model":42,"outputStyle":"new style"}"#).unwrap();
    approved[0].apply().unwrap();
    let settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(settings, json!({"outputStyle":"new style"}));
}

#[test]
fn doctor_checks_managed_fragments_even_when_one_cannot_be_parsed() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let managed = cwd.join("policy");
    let fragments = managed.join("managed-settings.d");
    std::fs::create_dir_all(&fragments).unwrap();
    std::fs::write(managed.join("managed-settings.json"), "{}\n").unwrap();
    std::fs::write(fragments.join("a.json"), "{ \n").unwrap();
    std::fs::write(fragments.join("b.json"), r#"{"permissions":{"deny":[42]}}"#).unwrap();
    std::fs::write(fragments.join(".hidden.json"), "invalid").unwrap();

    let report = report(cwd, None, InstructionSources::default(), None, &managed);
    assert!(report.contains("a.json: invalid JSON"), "{report}");
    assert!(
        report.contains("b.json · permissions.deny[0]: expected a string"),
        "{report}"
    );
    assert!(!report.contains(".hidden.json"), "{report}");
}

#[test]
fn disable_installation_checks_suppresses_installation_warnings() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let user = cwd.join("user");
    std::fs::create_dir(&user).unwrap();
    std::fs::write(
        user.join("settings.json"),
        r#"{"env":{"DISABLE_INSTALLATION_CHECKS":"1"}}"#,
    )
    .unwrap();
    let disabled = report(
        cwd,
        Some(&user),
        InstructionSources::ALL,
        None,
        &cwd.join("managed"),
    );
    assert!(
        !disabled.contains("Installation:"),
        "expected no installation warning: {disabled}"
    );
}
