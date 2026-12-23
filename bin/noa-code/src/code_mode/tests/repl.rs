use super::*;

#[tokio::test]
async fn repl_tool_executes_sandboxed_js_through_session_tools_and_permissions() {
    let dir = std::env::temp_dir().join(format!("noa-code-repl-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("sample.txt");
    std::fs::write(&file, "maxAttempts: 3\n").unwrap();

    let rules = Arc::new(PermissionRules::default());
    let (session_tools, _) = noa_code_tools::session_tools_with_file_feedback(
        PermissionMode::WorkspaceWrite,
        |_| true,
        ProtectedPaths::default(),
        rules.clone(),
        None,
        None,
    );
    let shared: Arc<[SharedTool]> = session_tools.into_iter().map(SharedTool::from).collect();
    let repl = ReplTool::new(shared, rules, |_| true);

    let output = repl
        .run(
            json!({
                "code": r#"
                        const before = await read("sample.txt");
                        await edit("sample.txt", "maxAttempts: 3", "maxAttempts: 5");
                        const after = await read("sample.txt");
                        ({ before: before.trim(), after: after.trim() });
                    "#
            }),
            &ToolContext { cwd: dir.clone() },
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!output.is_error, "{}", output.content);
    let parsed: Value = serde_json::from_str(&output.content).unwrap();
    assert!(
        parsed["result"]["before"]
            .as_str()
            .unwrap()
            .contains("maxAttempts: 3")
    );
    assert!(
        parsed["result"]["after"]
            .as_str()
            .unwrap()
            .contains("maxAttempts: 5")
    );
    assert_eq!(parsed["toolsUsed"], json!(["Read", "Edit"]));
}

#[tokio::test]
async fn repl_tool_enforces_permission_rules_and_timeout_and_redaction() {
    let dir = std::env::temp_dir().join(format!("noa-code-repl-perm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            &dir,
            &dir,
            false,
            json!({"permissions":{"deny":["REPL"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    let denied = ReplTool::new(Arc::from([]), Arc::new(rules), |_| true)
        .run(
            json!({ "code": "1 + 1" }),
            &ToolContext { cwd: dir.clone() },
        )
        .await;
    assert!(denied.is_error, "{}", denied.content);
    assert!(denied.content.contains("denied"), "{}", denied.content);

    let started = Instant::now();
    let timed_out = ReplTool::new(Arc::from([]), Arc::default(), |_| true)
        .with_timeout(Duration::from_millis(50))
        .run(
            json!({ "code": "const spin = () => { while (true) {} }; spin();" }),
            &ToolContext { cwd: dir.clone() },
        )
        .await;
    let _ = std::fs::remove_dir_all(&dir);
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(timed_out.is_error, "{}", timed_out.content);
    let parsed: Value = serde_json::from_str(&timed_out.content).unwrap();
    assert_eq!(parsed["error"], "JavaScript execution timed out.");

    let redacted = format_repl_replacement(&json!({
        "code": "cat notes.txt",
        "result": "REDACTED",
        "stdout": "",
        "stderr": "",
        "uncutOutputNote": "/tmp/secret.txt",
        "toolsUsed": ["Bash"]
    }))
    .unwrap();
    assert!(redacted.contains("REDACTED"));
    assert!(!redacted.contains("uncutOutputNote"));
    assert!(format_repl_replacement(&json!({ "code": 123 })).is_none());
}

#[tokio::test]
async fn pre_tool_use_hooks_refuse_bash_called_from_repl_code() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let dir = workspace.path().canonicalize().unwrap();
    let hooks = crate::sdk_hooks::configured_tool_hooks(
        &dir,
        json!({"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command": concat!(
            "printf '%s' '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",",
            "\"permissionDecision\":\"deny\",\"permissionDecisionReason\":\"no shell from code\"}}'"
        )}]}]}}),
    );
    let rules = Arc::new(PermissionRules::default());
    let (session_tools, _) = noa_code_tools::session_tools_with_file_feedback(
        PermissionMode::Full,
        |_| true,
        ProtectedPaths::default(),
        rules.clone(),
        None,
        None,
    );
    let shared: Arc<[SharedTool]> = session_tools.into_iter().map(SharedTool::from).collect();
    let repl = ReplTool::new(shared, rules, |_| true);
    let output = sdk_hooks::with_tool_hooks(
            Some(hooks),
            repl.run(
                json!({ "code": "await bash('touch ran-from-code.txt').catch((error) => String(error))" }),
                &ToolContext { cwd: dir.clone() },
            ),
        )
        .await;
    assert!(!dir.join("ran-from-code.txt").exists());
    let parsed: Value = serde_json::from_str(&output.content).unwrap();
    assert_eq!(parsed["refusedCalls"][0]["tool"], "Bash", "{parsed}");
    assert!(
        parsed["refusedCalls"][0]["reason"]
            .as_str()
            .unwrap()
            .contains("no shell from code"),
        "{parsed}"
    );
    assert!(
        parsed["result"]
            .as_str()
            .unwrap()
            .contains("no shell from code"),
        "{parsed}"
    );
}
