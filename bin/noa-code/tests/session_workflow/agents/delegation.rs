use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::noa_code_in_state;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::print_stream::PrintStream;
use crate::support::print_stream::stream_user;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::path::PathBuf;

#[test]
fn clearing_a_streamed_conversation_discards_its_subagent_addresses() {
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({
                "description":"Review","prompt":"Review this","name":"reviewer"
            }),
        )]),
        reply("Finished prior work.", "end_turn"),
        reply("Reviewed.", "end_turn"),
        tool_batch([(
            "followup",
            "SendMessage",
            json!({
                "to":"reviewer","message":"Review the next item."
            }),
        )]),
        reply("A fresh conversation.", "end_turn"),
    ]);
    let mut stream = PrintStream::start(&workspace, &server);
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440000",
        json!("First turn"),
    ));
    let first = stream.until("result");
    assert_eq!(first["result"], "Reviewed.");
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440001",
        json!("/clear"),
    ));
    let clear = stream.until("result");
    assert_ne!(clear["session_id"], first["session_id"]);
    stream.send(stream_user(
        "550e8400-e29b-41d4-a716-446655440002",
        json!("Follow up with reviewer"),
    ));
    assert_eq!(stream.until("result")["result"], "A fresh conversation.");
    stream.finish();
    let requests = server.requests();
    assert_eq!(requests.len(), 5);
    let old = &requests[2]["messages"][2]["content"][0];
    assert!(
        old["content"]
            .as_str()
            .unwrap()
            .contains("Agent name: reviewer")
    );
    let new = &requests[4]["messages"][2]["content"][0];
    assert_eq!(new["is_error"], true);
    assert_eq!(
        new["content"],
        "No subagent with that ID or name in this conversation."
    );
}

#[test]
fn agent_delegation_respects_tool_and_type_restrictions_and_returns_only_the_report() {
    let workspace = Workspace::new();
    std::fs::write(workspace.path("input.txt"), "child file contents").unwrap();
    let definitions = json!({
        "review":{"description":"Inspect a file","prompt":"Review only the requested file.","model":"haiku","tools":["Read","Write"]},
        "blocked":{"description":"Not approved for use","prompt":"Blocked agent instructions","tools":["Read"]}
    });
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "review",
                "Agent",
                json!({"description":"Inspect the file","prompt":"Inspect input.txt","subagent_type":"review"}),
            ),
            (
                "blocked",
                "Agent",
                json!({"description":"Another check","prompt":"Inspect again","subagent_type":"blocked"}),
            ),
        ]),
        tool_batch([
            ("read", "read", json!({"path":"input.txt"})),
            (
                "write",
                "write",
                json!({"path":"unexpected.txt","content":"tool not inherited"}),
            ),
        ]),
        reply("Review finished.", "end_turn"),
        reply("Final parent report.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--agents",
            &definitions.to_string(),
            "--settings",
            r#"{"permissions":{"deny":["Agent(blocked)"]}}"#,
            "--tools=Agent,Read",
            "--model",
            "sonnet",
            "--",
            "Parent-only request with additional details",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).0.contains("Final parent report."));
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[1]["model"], "claude-haiku-5-5");
    assert_eq!(
        requests[1]["system"][0]["text"],
        "Review only the requested file."
    );
    let specs = requests[1]["tools"].as_array().unwrap();
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0]["name"], "read");
    let child_prompt = requests[1]["messages"].to_string();
    assert!(child_prompt.contains("Inspect input.txt"));
    assert!(!child_prompt.contains("Parent-only request"));
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("child file contents")
    );
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("unknown tool: write")
    );
    assert!(!workspace.path("unexpected.txt").exists());
    let parent_history = requests[3]["messages"].to_string();
    assert!(parent_history.contains("Review finished."));
    assert!(parent_history.contains("denied by Claude Code settings"));
    assert!(!parent_history.contains("child file contents"));
}

#[test]
fn nested_agents_inherit_their_immediate_parents_tools_and_model_and_respect_the_depth_limit() {
    let workspace = Workspace::new();
    let definitions = json!({
        "coordinator":{"description":"Coordinates review","prompt":"Coordinate one review.","model":"haiku","tools":["Agent(unused, another)", "Read"]},
        "reviewer":{"description":"Reviews code","prompt":"Review the requested item.","tools":["Agent", "Read", "Write"]}
    });
    let delegate = |id, kind, prompt| {
        (
            id,
            "Agent",
            json!({"description":"Inspect","subagent_type":kind,"prompt":prompt}),
        )
    };
    let server = FakeAnthropic::serving(vec![
        tool_batch([delegate(
            "coordinate",
            "coordinator",
            "Coordinate this review",
        )]),
        tool_batch([delegate("review", "reviewer", "Review this item")]),
        tool_batch([
            delegate("too-deep", "reviewer", "One more level"),
            (
                "write",
                "write",
                json!({"path":"forbidden.txt","content":"should not be saved"}),
            ),
        ]),
        reply("Reviewer summary.", "end_turn"),
        reply("Coordinator summary.", "end_turn"),
        reply("Parent summary.", "end_turn"),
    ]);
    let output = noa_code_command(Some(&server), None)
        .env_remove("CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH")
        .env("XDG_STATE_HOME", &workspace.0)
        .current_dir(&workspace.0)
        .args([
            "-p",
            "--agents",
            &definitions.to_string(),
            "--settings",
            r#"{"env":{"CLAUDE_CODE_MAX_SUBAGENT_SPAWN_DEPTH":"2"}}"#,
            "--tools=Agent(coordinator, reviewer),Read,Write",
            "--model",
            "sonnet",
            "--",
            "Start a review in the parent",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).0.contains("Parent summary."));
    assert!(!workspace.path("forbidden.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    assert_eq!(requests[0]["model"], "claude-sonnet-5-5");
    assert_eq!(requests[1]["model"], "claude-haiku-5-5");
    assert_eq!(requests[2]["model"], "claude-haiku-5-5");
    assert_eq!(requests[2]["messages"].as_array().unwrap().len(), 1);
    assert!(
        requests[2]["messages"]
            .to_string()
            .contains("Review this item")
    );
    let child_tools = requests[2]["tools"].as_array().unwrap();
    assert_eq!(child_tools.len(), 1);
    assert_eq!(child_tools[0]["name"], "read");
    let failed_calls = requests[3]["messages"].to_string();
    assert!(failed_calls.contains("unknown tool: Agent"));
    assert!(failed_calls.contains("unknown tool: write"));
    assert!(
        requests[4]["messages"]
            .to_string()
            .contains("Reviewer summary.")
    );
    let parent_request = requests[5]["messages"].to_string();
    assert!(parent_request.contains("Coordinator summary."));
    assert!(!parent_request.contains("Reviewer summary."));
}

#[test]
fn worktree_isolation_in_the_definition_and_agent_call_confines_the_subagents_edits() {
    let workspace = Workspace::new();
    workspace.init_git();
    for (path, content) in [
        ("tracked.txt", "committed"),
        ("private.data", "denied fixture"),
        (".gitignore", "*.local\n"),
        (".worktreeinclude", "*.local\n"),
    ] {
        std::fs::write(workspace.path(path), content).unwrap();
    }
    workspace.git(&[
        "add",
        "tracked.txt",
        "private.data",
        ".gitignore",
        ".worktreeinclude",
    ]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    std::fs::write(workspace.path("tracked.txt"), "main edit").unwrap();
    std::fs::write(workspace.path("config.local"), "included fixture").unwrap();
    std::fs::write(workspace.path("excluded.local"), "excluded fixture").unwrap();
    let definitions = json!({
        "isolated":{"description":"Edit in isolation","prompt":"Make changes in the worktree.","isolation":"worktree"},
        "ordinary":{"description":"Edit as requested","prompt":"Make the requested changes."}
    });
    let server = FakeAnthropic::serving(vec![
        tool_batch([
            (
                "first",
                "Agent",
                json!({"description":"Use definition","prompt":"First edit","subagent_type":"isolated"}),
            ),
            (
                "second",
                "Agent",
                json!({"description":"Use argument","prompt":"Second edit","subagent_type":"ordinary","isolation":"worktree"}),
            ),
        ]),
        tool_batch([
            ("read-tracked", "read", json!({"path":"tracked.txt"})),
            ("read-config", "read", json!({"path":"config.local"})),
            ("read-private", "read", json!({"path":"private.data"})),
            (
                "edit",
                "write",
                json!({"path":"tracked.txt","content":"first worktree edit"}),
            ),
            (
                "escape",
                "write",
                json!({"path":workspace.path("tracked.txt"),"content":"unwanted edit"}),
            ),
        ]),
        reply("First worktree completed.", "end_turn"),
        tool_batch([(
            "edit",
            "write",
            json!({"path":"tracked.txt","content":"second worktree edit"}),
        )]),
        reply("Second worktree completed.", "end_turn"),
        reply("Both edits are ready.", "end_turn"),
    ]);
    let output = noa_code(
        Some(&server),
        &[
            "-p",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--agents",
            &definitions.to_string(),
            "--permission-mode",
            "bypassPermissions",
            "--settings",
            r#"{"permissions":{"deny":["Read(./private.data)","Read(./excluded.local)"]}}"#,
            "--tools=Agent,Read,Write",
            "--",
            "Make each edit in a different worktree",
        ],
        "",
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).0.contains("Both edits are ready."));
    assert_eq!(
        std::fs::read_to_string(workspace.path("tracked.txt")).unwrap(),
        "main edit"
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 6);
    let first_read = requests[2]["messages"].to_string();
    assert!(first_read.contains("committed"));
    assert!(first_read.contains("included fixture"));
    assert!(!first_read.contains("denied fixture"));
    let worktree_cwd = |request: &Value| {
        let content = request["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap();
        PathBuf::from(
            content
                .lines()
                .find_map(|line| line.strip_prefix("working directory: "))
                .unwrap(),
        )
    };
    let reports = requests[5]["messages"].to_string();
    for (request, content) in [(1, "first worktree edit"), (3, "second worktree edit")] {
        let cwd = worktree_cwd(&requests[request]);
        assert_eq!(cwd.parent().unwrap(), workspace.path(".claude/worktrees"));
        assert!(reports.contains(cwd.to_str().unwrap()));
        assert_eq!(
            std::fs::read_to_string(cwd.join("tracked.txt")).unwrap(),
            content
        );
        assert!(!cwd.join("excluded.local").exists());
    }
    assert_ne!(worktree_cwd(&requests[1]), worktree_cwd(&requests[3]));
}

#[test]
fn sending_a_message_after_restart_recreates_a_clean_subagent_worktree_at_its_original_base() {
    let workspace = Workspace::new();
    workspace.init_git();
    std::fs::write(workspace.path("tracked.txt"), "first commit").unwrap();
    let commit = || {
        workspace.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ])
    };
    workspace.git(&["add", "tracked.txt"]);
    commit();
    let transcript = workspace.path("parent.jsonl");
    let worker = r#"{"worker":{"description":"Review in isolation","prompt":"Inspect this worktree.","isolation":"worktree","model":"haiku","tools":["Read","Write"]}}"#;
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "launch",
            "Agent",
            json!({
                "description":"Review","name":"worker-one","subagent_type":"worker","prompt":"Check the starting point"
            }),
        )]),
        reply("Initial isolated result.", "end_turn"),
        reply("Parent initial result.", "end_turn"),
        tool_batch([(
            "resume",
            "SendMessage",
            json!({
                "to":"worker-one","message":"Continue in isolation."
            }),
        )]),
        tool_batch([
            ("read", "read", json!({"path":"tracked.txt"})),
            (
                "blocked",
                "write",
                json!({"path":workspace.path("tracked.txt"),"content":"unexpected"}),
            ),
            (
                "write",
                "write",
                json!({"path":"work.txt","content":"isolated change"}),
            ),
        ]),
        reply("Continued isolated result.", "end_turn"),
        reply("Parent final result.", "end_turn"),
    ]);
    let launch =
        |args: &[&str]| noa_code_in_state(Some(&server), args, "", None, Some(&workspace.0));
    let output = launch(&[
        "-p",
        "--cwd",
        workspace.0.to_str().unwrap(),
        "--session",
        transcript.to_str().unwrap(),
        "--agents",
        worker,
        "--permission-mode",
        "acceptEdits",
        "--tools=Agent,SendMessage,Read,Write",
        "--model",
        "sonnet",
        "--",
        "Begin isolated task",
    ]);
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        std::fs::read_dir(workspace.path(".claude/worktrees"))
            .unwrap()
            .count(),
        0
    );
    let requests = server.requests();
    let first_prompt = requests[1]["messages"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    let path = PathBuf::from(
        first_prompt
            .lines()
            .find_map(|line| line.strip_prefix("working directory: "))
            .unwrap(),
    );
    std::fs::write(workspace.path("tracked.txt"), "second commit").unwrap();
    workspace.git(&["add", "tracked.txt"]);
    commit();
    let output = launch(&[
        "-p",
        "--resume",
        transcript.to_str().unwrap(),
        "--permission-mode",
        "acceptEdits",
        "--tools=Agent,SendMessage,Read,Write",
        "--",
        "Follow up with worker-one",
    ]);
    assert!(output.status.success(), "{}", text(&output).1);
    let requests = server.requests();
    assert_eq!(requests.len(), 7);
    assert_eq!(requests[4]["messages"][0], requests[1]["messages"][0]);
    assert_eq!(
        requests[4]["messages"][1]["content"][0]["text"],
        "Initial isolated result."
    );
    assert_eq!(
        requests[4]["messages"][2]["content"][0]["text"],
        "Continue in isolation."
    );
    let results = requests[5]["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_array()
        .unwrap();
    assert!(
        results[0]["content"]
            .as_str()
            .unwrap()
            .contains("first commit")
    );
    assert_eq!(results[1]["is_error"], true);
    assert_eq!(results[2]["is_error"], false);
    assert_eq!(
        std::fs::read_to_string(path.join("work.txt")).unwrap(),
        "isolated change"
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("tracked.txt")).unwrap(),
        "second commit"
    );
}
