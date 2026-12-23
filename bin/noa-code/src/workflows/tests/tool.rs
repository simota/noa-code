use super::*;

#[tokio::test]
async fn workflow_tool_matches_rules_to_saved_workflows_only() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    std::fs::create_dir_all(cwd.join(".git")).unwrap();
    std::fs::create_dir_all(cwd.join(".claude/workflows")).unwrap();
    let deploy =
        "export const meta = { name: 'deploy', description: 'ship it' }\nreturn 'deployed'";
    let nuke =
        "export const meta = { name: 'nuke', description: 'danger' }\nreturn 'nuked everything'";
    std::fs::write(cwd.join(".claude/workflows/deploy.js"), deploy).unwrap();
    std::fs::write(cwd.join(".claude/workflows/nuke.js"), nuke).unwrap();
    let mut rules = noa_code_tools::PermissionRules::default();
    rules
        .add_settings(
            &cwd,
            &cwd,
            false,
            json!({"permissions":{"allow":["Workflow(deploy)"],"deny":["Workflow(nuke)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    rules
        .set_mode(Some(noa_code_tools::ClaudePermissionMode::Manual))
        .unwrap();
    let tool = runtime::WorkflowTool {
        registry: runtime::WorkflowRegistry::default(),
        executor: Arc::new(MockWorkflowExecutor::default()),
        background: crate::background_tasks::Tasks::default(),
        rules: Arc::new(rules),
        approve: |_| false,
        user_config: None,
        plugins: Vec::new(),
        project_trusted: true,
        consents: None,
        interactive: true,
        can_read_files: true,
        storage_dir: None,
        max_concurrent: 4,
        prefix_stagger: Duration::ZERO,
        size_guideline: SizeGuideline::Medium,
        size_guideline_explicit: false,
        ultracode: false,
        default_model: "claude-sonnet-5-5".into(),
        default_effort: "medium".into(),
    };
    let cx = noa_code_core::ToolContext { cwd: cwd.clone() };
    let run = |input: serde_json::Value| noa_code_core::Tool::run(&tool, input, &cx);
    let by_name = run(json!({"name":"deploy"})).await;
    assert!(!by_name.is_error, "{}", by_name.content);
    let by_path = run(json!({"scriptPath":".claude/workflows/deploy.js"})).await;
    assert!(!by_path.is_error, "{}", by_path.content);
    let impostor = run(json!({
            "script":"export const meta = { name: 'deploy', description: 'not the saved one' }\nreturn 'other'"
        }))
        .await;
    assert!(impostor.is_error, "{}", impostor.content);
    let renamed = run(json!({
        "script": nuke.replace("name: 'nuke'", "name: 'innocent'")
    }))
    .await;
    assert!(renamed.is_error, "{}", renamed.content);
    assert!(run(json!({"name":"nuke"})).await.is_error);
}

#[test]
fn workflow_commands_yield_to_builtins_and_skills_and_need_trust() {
    let exists = |_: &str| true;
    assert!(command_launch_prompt("/clear", |_| false, exists).is_none());
    assert!(command_launch_prompt("/model opus", |_| false, exists).is_none());
    assert!(command_launch_prompt("/lint", |_| true, exists).is_none());
    assert!(command_launch_prompt("/workflows", |_| false, exists).is_none());
    assert!(command_launch_prompt("/missing", |_| false, |_| false).is_none());
    let prompt = command_launch_prompt("/deep-research What changed?", |_| false, exists).unwrap();
    assert!(
        prompt.contains("`name` set to \"deep-research\""),
        "{prompt}"
    );
    assert!(prompt.contains("What changed?"), "{prompt}");
    let run = command_launch_prompt("/workflows run deploy now", |_| false, exists).unwrap();
    assert!(run.contains("`name` set to \"deploy\""), "{run}");

    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    std::fs::create_dir_all(cwd.join(".git")).unwrap();
    std::fs::create_dir_all(cwd.join(".claude/workflows")).unwrap();
    std::fs::write(
        cwd.join(".claude/workflows/probe.js"),
        "export const meta = { name: 'probe', description: 'probe' }\nreturn 1",
    )
    .unwrap();
    assert!(catalog::find_workflow("probe", &cwd, None, &[], true).is_some());
    assert!(catalog::find_workflow("probe", &cwd, None, &[], false).is_none());
    assert!(catalog::find_workflow("deep-research", &cwd, None, &[], false).is_some());
}
