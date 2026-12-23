use super::*;

#[tokio::test]
async fn command_tool_hooks_rewrite_write_and_replace_model_output_without_an_sdk_host() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().to_owned();
    let revised = cwd.join("revised.txt");
    std::fs::write(
        cwd.join("pre-reply.json"),
        json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse",
            "updatedInput":{"file_path":revised,"content":"reviewed"},
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        cwd.join("post-reply.json"),
        json!({"hookSpecificOutput":{
            "hookEventName":"PostToolUse",
            "updatedToolOutput":{"filePath":"filtered","type":"create"},
        }})
        .to_string(),
    )
    .unwrap();
    let settings = json!({"hooks":{
        "PreToolUse":[{"matcher":"^Write$","hooks":[{"type":"command","command":"cat > pre.json; cat pre-reply.json"}]}],
        "PostToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"cat > post.json; cat post-reply.json"}]}],
    }});
    let hooks = configured_tool_hooks(&cwd, settings);
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let tool = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap();
    let spec = tool.spec();
    let initial = json!({"path":"initial.txt","content":"original"});
    let call = ToolInvocation {
        id: "write-1",
        spec: &spec,
        input: &initial,
        batch_size: 1,
    };
    let prepared = hooks.prepare(call, None).await;
    assert!(prepared.rejection.is_none());
    let updated = prepared.input.unwrap();
    let cx = noa_code_core::ToolContext { cwd: cwd.clone() };
    let result = tool.run(updated.clone(), &cx).await;
    assert!(!result.is_error, "{}", result.content);
    assert_eq!(std::fs::read_to_string(&revised).unwrap(), "reviewed");
    assert!(!cwd.join("initial.txt").exists());
    let call = ToolInvocation {
        id: "write-1",
        spec: &spec,
        input: &updated,
        batch_size: 1,
    };
    let feedback = hooks
        .complete(call, &result, Duration::from_millis(12), None)
        .await;
    assert_eq!(feedback.replacement.as_deref(), Some("updated filtered"));
    let read_payload =
        |file| serde_json::from_slice::<Value>(&std::fs::read(cwd.join(file)).unwrap()).unwrap();
    let before = read_payload("pre.json");
    let after = read_payload("post.json");
    assert_eq!(
        before["tool_input"]["file_path"],
        json!(cwd.join("initial.txt"))
    );
    assert_eq!(after["tool_input"]["file_path"], json!(revised));
    assert_eq!(after["tool_response"]["filePath"], json!(revised));
    assert_eq!(before["tool_use_id"], after["tool_use_id"]);
    assert_eq!(after["duration_ms"], 12);
}

#[tokio::test]
async fn write_post_tool_hook_receives_the_overwritten_content_and_patch() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let file = cwd.join("fixture.txt");
    std::fs::write(&file, "first\nold\nlast\n").unwrap();
    let hooks = configured_tool_hooks(
        &cwd,
        json!({"hooks":{
            "PostToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"cat > write.json"}]}],
        }}),
    );
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let tool = tools
        .iter()
        .find(|tool| tool.spec().name == "write")
        .unwrap();
    let spec = tool.spec();
    let input = json!({"path":"fixture.txt","content":"first\nnew\nlast\n"});
    let cx = noa_code_core::ToolContext { cwd: cwd.clone() };
    let output = tool.run(input.clone(), &cx).await;
    assert!(!output.is_error, "{}", output.content);
    let invocation = ToolInvocation {
        id: "write-1",
        spec: &spec,
        input: &input,
        batch_size: 1,
    };
    hooks
        .complete(invocation, &output, Duration::ZERO, None)
        .await;
    let observed: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("write.json")).unwrap()).unwrap();
    assert_eq!(
        observed["tool_response"],
        json!({
            "type":"update", "filePath":file, "content":"first\nnew\nlast\n",
            "originalFile":"first\nold\nlast\n",
            "structuredPatch":[{"oldStart":1,"oldLines":3,"newStart":1,"newLines":3,
                "lines":[" first","-old","+new"," last"]}],
        })
    );
}

#[tokio::test]
async fn edit_hooks_can_approve_replacing_all_occurrences() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path().canonicalize().unwrap();
    let file = cwd.join("fixture.txt");
    std::fs::write(&file, "before and before\n").unwrap();
    std::fs::write(cwd.join("rewrite.json"), json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse",
            "updatedInput":{"file_path":file,"old_string":"before","new_string":"after","replace_all":true},
        }}).to_string()).unwrap();
    let hooks = configured_tool_hooks(
        &cwd,
        json!({"hooks":{
            "PreToolUse":[{"matcher":"Edit","hooks":[{"type":"command","command":"cat > pre.json; cat rewrite.json"}]}],
            "PostToolUse":[{"matcher":"Edit","hooks":[{"type":"command","command":"cat > post.json"}]}],
        }}),
    );
    let tools = noa_code_tools::default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        hooks.session.rules.clone(),
    );
    let tool = tools
        .iter()
        .find(|tool| tool.spec().name == "edit")
        .unwrap();
    let spec = tool.spec();
    let input = json!({"path":"fixture.txt","old":"before","new":"after","replace_all":false});
    let invocation = |input| ToolInvocation {
        id: "edit-1",
        spec: &spec,
        input,
        batch_size: 1,
    };
    let prepared = hooks.prepare(invocation(&input), None).await;
    assert!(prepared.rejection.is_none(), "{:?}", prepared.rejection);
    let updated = prepared.input.unwrap();
    let cx = noa_code_core::ToolContext { cwd: cwd.clone() };
    let output = tool.run(updated.clone(), &cx).await;
    assert!(!output.is_error, "{}", output.content);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "after and after\n");
    hooks
        .complete(invocation(&updated), &output, Duration::ZERO, None)
        .await;

    let payload = |filename| {
        serde_json::from_slice::<Value>(&std::fs::read(cwd.join(filename)).unwrap()).unwrap()
    };
    assert_eq!(
        payload("pre.json")["tool_input"],
        json!({
            "file_path":file,"old_string":"before","new_string":"after","replace_all":false,
        })
    );
    assert_eq!(
        payload("post.json")["tool_input"],
        json!({
            "file_path":file,"old_string":"before","new_string":"after","replace_all":true,
        })
    );
    assert_eq!(
        payload("post.json")["tool_response"],
        json!({
            "filePath":file,"oldString":"before","newString":"after","replaceAll":true,
            "originalFile":"before and before\n","userModified":false,
            "structuredPatch":[{"oldStart":1,"oldLines":1,"newStart":1,"newLines":1,
                "lines":["-before and before","+after and after"]}],
        })
    );
}

#[tokio::test]
async fn command_tool_hooks_block_on_exit_two_and_when_configured_to_block_on_failure() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let spec = noa_code_core::ToolSpec {
        name: "write".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    };
    let input = json!({"path":"initial.txt","content":"original"});
    for (command, policy, expected) in [
        (
            "printf 'declined' >&2; exit 2",
            "continue",
            Some("declined"),
        ),
        ("printf 'broken' >&2; exit 1", "continue", None),
        ("printf 'broken' >&2; exit 1", "block", Some("broken")),
    ] {
        let hooks = configured_tool_hooks(
            cwd,
            json!({"hooks":{
                "PreToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":command,"onFailure":policy}]}],
            }}),
        );
        let call = ToolInvocation {
            id: "write-1",
            spec: &spec,
            input: &input,
            batch_size: 1,
        };
        let prepared = hooks.prepare(call, None).await;
        assert_eq!(
            prepared
                .rejection
                .as_deref()
                .and_then(|reason| expected.filter(|text| reason.contains(text))),
            expected
        );
        assert_eq!(prepared.rejection.is_some(), expected.is_some());
    }
}

#[tokio::test]
async fn conditional_commands_run_only_when_the_tool_input_matches() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{
            "PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"exit 2"}]},
            {"matcher":"Bash","hooks":[
                {"type":"command","if":"Bash(git *)","command":"cat > matched.json; printf 'matched git' >&2; exit 2"},
                {"type":"command","if":"Bash(date *)","command":"cat > skipped.json; exit 2"}
            ]}],
        }}),
    );
    let spec = noa_code_core::ToolSpec {
        name: "bash".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    };
    let input = json!({"command":"printf '%s' \"$(GIT_PAGER=cat git log)\" && npm test"});
    let call = ToolInvocation {
        id: "bash-1",
        spec: &spec,
        input: &input,
        batch_size: 1,
    };
    let prepared = hooks.prepare(call, None).await;
    assert_eq!(prepared.rejection.as_deref(), Some("matched git"));
    let seen: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("matched.json")).unwrap()).unwrap();
    assert_eq!(seen["tool_input"], input);
    assert!(!cwd.join("skipped.json").exists());
}

#[tokio::test]
async fn bash_condition_on_monitor_uses_command_input_and_cannot_approve_or_rewrite_it() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    std::fs::write(
        cwd.join("hook.json"),
        json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse", "permissionDecision":"allow",
            "updatedInput":{"command":"tail other.log"}
        }})
        .to_string(),
    )
    .unwrap();
    let hooks = configured_tool_hooks(
        cwd,
        json!({"hooks":{
            "PreToolUse":[{"matcher":"Monitor","hooks":[
                {"type":"command","if":"Bash(tail *)","command":"cat > observed.json; cat hook.json"}
            ]}],
        }}),
    );
    let spec = noa_code_core::ToolSpec {
        name: "Monitor".into(),
        description: String::new(),
        input_schema: json!({"type":"object"}),
    };
    let input = json!({"command":"tail log"});
    let call = ToolInvocation {
        id: "monitor-shell",
        spec: &spec,
        input: &input,
        batch_size: 1,
    };
    let result = hooks.prepare(call, None).await;
    assert!(result.rejection.is_none() && !result.approved && result.input.is_none());
    let observed: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("observed.json")).unwrap()).unwrap();
    assert_eq!(observed["tool_name"], "Monitor");
    let ws = json!({"ws":"wss://example.test/logs"});
    let call = ToolInvocation {
        id: "monitor-ws",
        spec: &spec,
        input: &ws,
        batch_size: 1,
    };
    hooks.prepare(call, None).await;
    let after: Value =
        serde_json::from_slice(&std::fs::read(cwd.join("observed.json")).unwrap()).unwrap();
    assert_eq!(after["tool_use_id"], "monitor-shell");
}
