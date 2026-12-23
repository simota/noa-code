use crate::support::cli::text;
use crate::support::mcp_fixtures::mcp_stdio_initialized_command;
use crate::support::mcp_fixtures::mcp_stdio_request;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::process::Command;

#[test]
fn mcp_serve_creates_keeps_and_removes_worktrees_with_workspace_permissions() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/.claude.json"),
        json!({"projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        json!({
            "permissions":{"allow":["Bash"]},
            "worktree":{"baseRef":"head"}
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(workspace.path("note.txt"), "original\n").unwrap();
    workspace.git(&["add", "note.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
    let mut next = 1;
    let mut call = |name: &str, arguments: Value| {
        let reply = mcp_stdio_request(
            &mut stream,
            json!(next),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        next += 1;
        assert!(reply["error"].is_null(), "{reply}");
        reply["result"].clone()
    };
    let response = |result: Value| {
        assert!(result["isError"].is_null(), "{result}");
        serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    let reject = |result: Value| {
        assert_eq!(result["isError"], true, "{result}");
        result["content"][0]["text"].as_str().unwrap().to_owned()
    };
    let original = response(call("Bash", json!({"command":"printf '%s' \"$PWD\""})));
    assert_eq!(original["stdout"], workspace.0.to_str().unwrap());
    reject(call("ExitWorktree", json!({"action":"keep"})));
    reject(call("EnterWorktree", json!({"name":"../escape"})));
    reject(call("EnterWorktree", json!({"name":"feature","path":"."})));
    let created = response(call("EnterWorktree", json!({"name":"feature/one"})));
    let root = workspace.path(".claude/worktrees/feature+one");
    assert_eq!(created["worktreePath"], json!(root));
    assert_eq!(created["worktreeBranch"], "worktree-feature+one");
    assert_eq!(
        response(call("Bash", json!({"command":"printf '%s' \"$PWD\""})))["stdout"],
        root.to_str().unwrap()
    );
    reject(call("EnterWorktree", json!({"name":"nested"})));
    reject(call(
        "Write",
        json!({"file_path":workspace.path("note.txt"),"content":"crossed boundary"}),
    ));
    assert_eq!(
        response(call("Read", json!({"file_path":"note.txt"})))["file"]["content"],
        "original"
    );
    response(call(
        "Edit",
        json!({"file_path":"note.txt","old_string":"original","new_string":"worktree"}),
    ));
    assert!(reject(call("ExitWorktree", json!({"action":"remove"}))).contains("1 uncommitted"));
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "worktree\n"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("note.txt")).unwrap(),
        "original\n"
    );
    let kept = response(call("ExitWorktree", json!({"action":"keep"})));
    assert_eq!(kept["restoredCwd"], json!(workspace.0));
    assert!(root.is_dir());
    assert_eq!(
        response(call("Read", json!({"file_path":"note.txt"})))["file"]["content"],
        "original"
    );
    assert_eq!(
        response(call("EnterWorktree", json!({"name":"feature/one"})))["worktreePath"],
        json!(root)
    );

    let mut other = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
    let entered = mcp_stdio_request(
        &mut other,
        json!(1),
        "tools/call",
        json!({"name":"EnterWorktree","arguments":{"path":root}}),
    );
    assert!(entered["result"]["isError"].is_null(), "{entered}");
    assert!(
        reject(call(
            "ExitWorktree",
            json!({"action":"remove","discard_changes":true})
        ))
        .contains("Another session")
    );
    other.finish();

    let git_in_worktree = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
    };
    git_in_worktree(&["update-index", "--assume-unchanged", "note.txt"]);
    assert!(
        reject(call("ExitWorktree", json!({"action":"remove"}))).contains("hide local changes")
    );
    assert_eq!(
        std::fs::read_to_string(root.join("note.txt")).unwrap(),
        "worktree\n"
    );
    git_in_worktree(&["update-index", "--no-assume-unchanged", "note.txt"]);
    std::fs::write(root.join("committed.txt"), "worktree commit\n").unwrap();
    git_in_worktree(&["add", "committed.txt"]);
    git_in_worktree(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "worktree commit",
    ]);
    assert!(reject(call("ExitWorktree", json!({"action":"remove"}))).contains("1 unmerged"));

    let job = response(call(
        "Bash",
        json!({"command":"sleep 30","run_in_background":true}),
    ));
    assert!(job["backgroundTaskId"].is_string(), "{job}");
    assert!(
        reject(call("ExitWorktree", json!({"action":"remove"}))).contains("running background")
    );
    let removed = response(call(
        "ExitWorktree",
        json!({"action":"remove","discard_changes":true}),
    ));
    assert_eq!(removed["discardedFiles"], 1);
    assert_eq!(removed["discardedCommits"], 1);
    assert!(!root.exists());
    let branches = Command::new("git")
        .current_dir(&workspace.0)
        .args(["branch", "--list", "worktree-feature+one"])
        .output()
        .unwrap();
    assert!(branches.status.success() && branches.stdout.is_empty());
    stream.finish();
}

#[test]
fn mcp_serve_enters_existing_worktrees_without_taking_removal_ownership() {
    let workspace = Workspace::new();
    let existing = Workspace::new();
    workspace.init_git();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"deny":["Read(./hidden.txt)"]}}"#,
    )
    .unwrap();
    std::fs::write(workspace.path("note.txt"), "test\n").unwrap();
    std::fs::write(workspace.path("hidden.txt"), "blocked\n").unwrap();
    workspace.git(&["add", "note.txt", "hidden.txt"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    workspace.git(&[
        "worktree",
        "add",
        "-qb",
        "external",
        existing.0.to_str().unwrap(),
    ]);
    std::fs::write(existing.path("note.txt"), "external\n").unwrap();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
    let mut next = 1;
    let mut call = |name: &str, arguments: Value| {
        let reply = mcp_stdio_request(
            &mut stream,
            json!(next),
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        );
        next += 1;
        reply["result"].clone()
    };
    let blocked = call("EnterWorktree", json!({"name":"untrusted"}));
    assert_eq!(blocked["isError"], true, "{blocked}");
    let entered = call("EnterWorktree", json!({"path":existing.0}));
    assert!(entered["isError"].is_null(), "{entered}");
    let read = call("Read", json!({"file_path":"note.txt"}));
    let read: Value = serde_json::from_str(read["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(read["file"]["content"], "external");
    let denied = call("Read", json!({"file_path":"hidden.txt"}));
    assert_eq!(denied["isError"], true, "{denied}");
    let blocked = call(
        "ExitWorktree",
        json!({"action":"remove","discard_changes":true}),
    );
    assert_eq!(blocked["isError"], true, "{blocked}");
    let kept = call("ExitWorktree", json!({"action":"keep"}));
    assert!(kept["isError"].is_null(), "{kept}");
    assert_eq!(
        std::fs::read_to_string(existing.path("note.txt")).unwrap(),
        "external\n"
    );
    assert!(!workspace.path(".claude/worktrees/untrusted").exists());
    stream.finish();

    std::fs::write(
        workspace.path("config/settings.json"),
        r#"{"permissions":{"blockWritesOutsideWorkingDirectories":true}}"#,
    )
    .unwrap();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
    let listed = mcp_stdio_request(&mut stream, json!(1), "tools/list", json!({}));
    for tool in listed["result"]["tools"].as_array().unwrap() {
        assert!(
            tool["name"] != "EnterWorktree" && tool["name"] != "ExitWorktree",
            "{tool}"
        );
    }
    let blocked = mcp_stdio_request(
        &mut stream,
        json!(2),
        "tools/call",
        json!({"name":"EnterWorktree","arguments":{"path":existing.0}}),
    );
    assert_eq!(blocked["error"]["code"], -32602, "{blocked}");
    stream.finish();
}

#[test]
fn mcp_serve_creates_and_removes_hook_worktrees_with_explicit_discard() {
    for (remove_hook, kept) in [
        (
            Some("cat > remove-input.json; git worktree remove --force -- ./custom && exit 4"),
            false,
        ),
        (None, false),
        (Some("cat > remove-input.json; exit 4"), true),
    ] {
        let workspace = Workspace::new();
        workspace.init_git();
        std::fs::write(workspace.path("origin.txt"), "origin\n").unwrap();
        workspace.git(&["add", "origin.txt"]);
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "initial",
        ]);
        std::fs::create_dir(workspace.path("config")).unwrap();
        std::fs::create_dir(workspace.path(".claude")).unwrap();
        let mut settings = json!({"hooks":{
            "WorktreeCreate":[{"hooks":[{"type":"command",
                "command":"cat > create-input.json; git worktree add -qb hook-branch -- ./custom && printf 'checkout ready\\n./custom\\n'"}]}]
        }});
        if let Some(command) = remove_hook {
            settings["hooks"]["WorktreeRemove"] =
                json!([{"hooks":[{"type":"command","command":command}]}]);
        }
        std::fs::write(
            workspace.path(".claude/settings.json"),
            settings.to_string(),
        )
        .unwrap();

        let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
        let denied = mcp_stdio_request(
            &mut stream,
            json!(1),
            "tools/call",
            json!({"name":"EnterWorktree","arguments":{"name":"untrusted"}}),
        );
        assert_eq!(denied["result"]["isError"], true, "{denied}");
        assert!(!workspace.path("create-input.json").exists());
        stream.finish();
        std::fs::write(
            workspace.path("config/.claude.json"),
            json!({"projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":true}}})
                .to_string(),
        )
        .unwrap();

        let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
        let mut id = 1;
        let mut call = |name: &str, arguments: Value| {
            let reply = mcp_stdio_request(
                &mut stream,
                json!(id),
                "tools/call",
                json!({"name":name,"arguments":arguments}),
            );
            id += 1;
            assert!(reply["error"].is_null(), "{reply}");
            reply["result"].clone()
        };
        let payload = |result: Value| {
            assert!(result["isError"].is_null(), "{result}");
            serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        let entered = payload(call("EnterWorktree", json!({"name":"topic/nested"})));
        assert_eq!(entered["worktreePath"], json!(workspace.path("custom")));
        assert!(entered["worktreeBranch"].is_null(), "{entered}");
        let input: Value =
            serde_json::from_slice(&std::fs::read(workspace.path("create-input.json")).unwrap())
                .unwrap();
        assert_eq!(input["hook_event_name"], "WorktreeCreate");
        assert_eq!(input["cwd"], json!(workspace.0));
        assert_eq!(input["name"], "topic+nested");
        assert!(
            input["session_id"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        );
        payload(call(
            "Write",
            json!({"file_path":"work.txt","content":"fixture change"}),
        ));
        assert!(workspace.path("custom/work.txt").is_file());
        let denied = call("ExitWorktree", json!({"action":"remove"}));
        assert_eq!(denied["isError"], true, "{denied}");
        assert!(!workspace.path("remove-input.json").exists());

        let removed = payload(call(
            "ExitWorktree",
            json!({"action":"remove","discard_changes":true}),
        ));
        assert_eq!(removed["action"], "remove");
        assert_eq!(removed["restoredCwd"], json!(workspace.0));
        assert_eq!(workspace.path("custom").exists(), kept);
        if kept {
            assert!(
                removed["message"]
                    .as_str()
                    .unwrap()
                    .contains("kept the directory")
            );
            assert!(workspace.path("custom/work.txt").is_file());
        }
        let branch = Command::new("git")
            .current_dir(&workspace.0)
            .args(["branch", "--list", "hook-branch"])
            .output()
            .unwrap();
        assert!(branch.status.success() && !branch.stdout.is_empty());
        let event = workspace.path("remove-input.json");
        if remove_hook.is_some() {
            let event: Value = serde_json::from_slice(&std::fs::read(event).unwrap()).unwrap();
            assert_eq!(event["hook_event_name"], "WorktreeRemove");
            assert_eq!(event["session_id"], input["session_id"]);
            assert_eq!(event["cwd"], json!(workspace.0));
            assert_eq!(event["worktree_path"], json!(workspace.path("custom")));
        } else {
            assert!(!event.exists());
        }
        stream.finish();
    }
}

#[test]
fn mcp_serve_rejects_a_hook_directory_that_shares_its_parent_git_checkout() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::create_dir(workspace.path("config")).unwrap();
    std::fs::create_dir(workspace.path(".claude")).unwrap();
    std::fs::write(
        workspace.path("config/.claude.json"),
        json!({"projects":{(workspace.0.to_str().unwrap()):{"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path(".claude/settings.json"),
        json!({"hooks":{"WorktreeCreate":[{"hooks":[{"type":"command","command":"mkdir ./custom && printf './custom\\n'"}]}]}}).to_string(),
    ).unwrap();
    let mut stream = mcp_stdio_initialized_command(&workspace, "2025-11-25", &[], None);
    let denied = mcp_stdio_request(
        &mut stream,
        json!(1),
        "tools/call",
        json!({
            "name":"EnterWorktree","arguments":{"name":"fixture"},
        }),
    );
    assert_eq!(denied["result"]["isError"], true, "{denied}");
    assert!(
        denied["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Git resolves to a different working tree"),
        "{denied}"
    );
    let write = mcp_stdio_request(
        &mut stream,
        json!(2),
        "tools/call",
        json!({
            "name":"Write","arguments":{"file_path":"scope.txt","content":"origin"},
        }),
    );
    assert!(write["result"]["isError"].is_null(), "{write}");
    assert!(workspace.path("scope.txt").is_file());
    assert!(!workspace.path("custom/scope.txt").exists());
    stream.finish();
}
