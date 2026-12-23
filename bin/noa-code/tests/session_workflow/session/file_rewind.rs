use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn print_rewind_aliases_return_a_local_notice_without_opening_a_provider() {
    let workspace = Workspace::new();
    for command in ["/rewind", "/undo", "/checkpoint"] {
        let output = noa_code(
            None,
            &[
                "-p",
                "--cwd",
                workspace.0.to_str().unwrap(),
                "--output-format",
                "json",
                command,
            ],
            "",
        );
        let (stdout, stderr) = text(&output);
        assert!(output.status.success(), "{stderr}");
        let result: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(
            result["result"],
            format!("{command} isn't available in this environment.")
        );
    }
}

#[tokio::test]
async fn sdk_file_rewind_preview_and_standalone_restore_work_without_a_model() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, TaskInput};
    use noa_code_core::{Block, Message, Role, ToolContext};
    use noa_code_tools::{PermissionMode, ProtectedPaths, checkpoints};

    let workspace = Workspace::new();
    let file = workspace.path("tracked.txt");
    std::fs::write(&file, "original\n").unwrap();
    let store = checkpoints::FileCheckpoints::new(
        workspace.path("noa-code/file-checkpoints"),
        workspace.0.clone(),
        Arc::default(),
        PermissionMode::WorkspaceWrite,
        ProtectedPaths::default(),
    );
    let checkpoint_id = "1590953a-d497-4d61-a85a-70cd37057743";
    let uuid = "c6742796-511f-4718-9f89-02ce2507ed38";
    let checkpoint = store.begin(checkpoint_id, None).unwrap();
    let tool = noa_code_tools::default_tools(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    )
    .into_iter()
    .find(|tool| tool.spec().name == "write")
    .unwrap();
    let result = checkpoints::with_checkpoint(
        Some(checkpoint),
        tool.run(
            json!({"path":"tracked.txt","content":"changed\nadded\n"}),
            &ToolContext {
                cwd: workspace.0.clone(),
            },
        ),
    )
    .await;
    assert!(!result.is_error, "{}", result.content);
    let path = workspace.path("journal.jsonl");
    let mut journal = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Fixture.".into(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    journal.set_next_task(Some(TaskInput {
        text: "Edit fixture".into(),
        findings: None,
        handoff: None,
        checkpoint: Some(checkpoint_id.into()),
        message_uuid: Some(uuid.into()),
        turn_effort: None,
        invoked_skills: Vec::new(),
    }));
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("Edit fixture".into())],
            },
            None,
        )
        .unwrap();
    drop(journal);
    let original_journal = std::fs::read(&path).unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true")
            .args(["-p", "--resume", path.to_str().unwrap()]);
        command
    };
    let mut preview = command()
        .args([
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = preview.stdin.take().unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"type":"user","message":{"role":"user","content":""}})
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"type":"control_request","request_id":"preview","request":{
            "subtype":"rewind_files","user_message_id":uuid,"dry_run":true
        }})
    )
    .unwrap();
    drop(stdin);
    let preview = preview.wait_with_output().unwrap();
    assert!(preview.status.success(), "{}", text(&preview).1);
    let stdout = text(&preview).0;
    let events: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let [init, result, rewind] = events.as_slice() else {
        panic!("expected initialization, result, and rewind response: {stdout}");
    };
    assert_eq!(init["type"], "system");
    assert_eq!(init["subtype"], "init");
    assert_eq!(result["type"], "result");
    assert_eq!(result["subtype"], "success");
    assert_eq!(rewind["type"], "control_response");
    assert_eq!(
        rewind["response"]["response"],
        json!({
            "canRewind":true, "filesChanged":[file], "insertions":1,"deletions":2
        })
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed\nadded\n");
    let output = command()
        .args(["--rewind-files", uuid, "--no-session-persistence"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    assert_eq!(
        text(&output).0,
        format!("Files rewound to state at message {uuid}\n")
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), "original\n");
    assert_eq!(std::fs::read(path).unwrap(), original_journal);
}

#[test]
fn sdk_file_rewind_respects_checkpoint_environment_overrides() {
    let request = json!({
        "type": "control_request",
        "request_id": "preview",
        "request": {
            "subtype": "rewind_files",
            "user_message_id": "c6742796-511f-4718-9f89-02ce2507ed38",
            "dry_run": true,
        }
    });
    for (shell_enable, shell_disable, settings, enabled) in [
        ("true", "0", json!({"fileCheckpointingEnabled":false}), true),
        ("1", "true", json!({"fileCheckpointingEnabled":true}), false),
        ("0", "0", json!({"fileCheckpointingEnabled":true}), false),
        (
            "0",
            "0",
            json!({"env":{"CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING":"yes"}}),
            true,
        ),
        (
            "true",
            "0",
            json!({"env":{"CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING":" ON "}}),
            false,
        ),
        (
            "true",
            "1",
            json!({"env":{"CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING":"false"}}),
            true,
        ),
    ] {
        let workspace = Workspace::new();
        let mut child = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", shell_enable)
            .env("CLAUDE_CODE_DISABLE_FILE_CHECKPOINTING", shell_disable)
            .args([
                "-p",
                "--verbose",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--settings",
                &settings.to_string(),
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let reply: Value = serde_json::from_str(text(&output).0.trim()).unwrap();
        let expected = if enabled {
            "No file checkpoint found for this message."
        } else {
            "File rewinding is not enabled."
        };
        assert_eq!(
            reply["response"]["response"],
            json!({"canRewind":false,"error":expected}),
            "{settings}"
        );
    }
}

#[test]
fn standalone_file_rewind_applies_the_checkpoint_retention_setting() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, TaskInput};
    use noa_code_core::{Block, Message, Role};
    use noa_code_tools::{PermissionMode, ProtectedPaths, checkpoints::FileCheckpoints};

    let workspace = Workspace::new();
    let state = workspace.path("noa-code/file-checkpoints");
    let store = FileCheckpoints::new(
        state.clone(),
        workspace.0.clone(),
        Arc::default(),
        PermissionMode::WorkspaceWrite,
        ProtectedPaths::default(),
    );
    let id = "2aa57669-1357-42b3-9962-d0103dca3f6e";
    drop(store.begin(id, None).unwrap());
    let activity = state.join(format!("{id}.activity"));
    std::fs::File::open(&activity)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(2 * 86_400))
        .unwrap();

    let transcript = workspace.path("prior.jsonl");
    let mut journal = Session::create(
        &transcript,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Fixture.".into(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    journal.set_next_task(Some(TaskInput {
        text: "Fixture request".into(),
        findings: None,
        handoff: None,
        checkpoint: Some(id.into()),
        message_uuid: Some(id.into()),
        turn_effort: None,
        invoked_skills: Vec::new(),
    }));
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("Fixture request".into())],
            },
            None,
        )
        .unwrap();
    drop(journal);
    let original = std::fs::read(&transcript).unwrap();
    let rewind = |options: &[&str]| {
        noa_code_command(None, None)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true")
            .args(["-p", "--rewind-files", id, "--resume"])
            .arg(&transcript)
            .args(options)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let standard = rewind(&[]);
    assert!(standard.status.success(), "{}", text(&standard).1);
    let invalid = rewind(&["--settings", r#"{"cleanupPeriodDays":0}"#]);
    assert!(invalid.status.success(), "{}", text(&invalid).1);
    assert!(text(&invalid).1.contains("retention settings are invalid"));
    let detached = rewind(&[
        "--no-session-persistence",
        "--settings",
        r#"{"cleanupPeriodDays":1}"#,
    ]);
    assert!(detached.status.success(), "{}", text(&detached).1);
    assert!(activity.is_file());

    let expired = rewind(&["--settings", r#"{"cleanupPeriodDays":1}"#]);
    assert!(!expired.status.success(), "{}", text(&expired).0);
    assert!(text(&expired).1.contains("No file checkpoint"));
    assert!(!activity.exists() && !state.join(format!("{id}.json")).exists());
    assert_eq!(std::fs::read(&transcript).unwrap(), original);
}

#[test]
fn a_print_fork_preserves_the_source_file_checkpoints_even_without_a_follow_up() {
    use noa_code_agent::{MessageLog, Session, SessionConfig, TaskInput};
    use noa_code_core::{Block, Message, Role, StopReason};
    use noa_code_tools::{PermissionMode, ProtectedPaths, checkpoints::FileCheckpoints};

    let workspace = Workspace::new();
    let state = workspace.path("noa-code/file-checkpoints");
    let store = FileCheckpoints::new(
        state.clone(),
        workspace.0.clone(),
        Arc::default(),
        PermissionMode::WorkspaceWrite,
        ProtectedPaths::default(),
    );
    let transcript = workspace.path("prior.jsonl");
    let mut journal = Session::create(
        &transcript,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Fixture.".into(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    let ids = (0..102)
        .map(|index| format!("69f51164-55ea-4342-abca-{index:012x}"))
        .collect::<Vec<_>>();
    let publish = |history: &[String]| {
        let (id, previous) = history.split_last().unwrap();
        drop(
            store
                .begin_with_history(id, previous.iter().map(String::as_str))
                .unwrap(),
        );
        store
            .publish_window(history.iter().map(String::as_str))
            .unwrap();
    };
    for (index, id) in ids[..100].iter().enumerate() {
        journal.set_next_task(Some(TaskInput {
            text: "Fixture request".into(),
            findings: None,
            handoff: None,
            checkpoint: Some(id.clone()),
            message_uuid: Some(id.clone()),
            turn_effort: None,
            invoked_skills: Vec::new(),
        }));
        journal
            .append(
                &Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Fixture request".into())],
                },
                None,
            )
            .unwrap();
        journal
            .append(
                &Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text("Recorded response.".into())],
                },
                Some(&StopReason::EndTurn),
            )
            .unwrap();
        publish(&ids[..=index]);
    }
    journal.complete("Recorded response.").unwrap();
    drop(journal);

    let fork_id = "2aa57669-1357-42b3-9962-d0103dca3f6e";
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &workspace.0)
            .env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "true")
            .stdin(Stdio::null());
        command
    };
    let forked = command()
        .args(["-p", "--fork-session", "--session-id", fork_id, "--resume"])
        .arg(&transcript)
        .output()
        .unwrap();
    assert!(forked.status.success(), "{}", text(&forked).1);
    assert_eq!(text(&forked).0, "Recorded response.\n");

    publish(&ids[..101]);
    let fork = workspace.path(&format!("noa-code/sessions/{fork_id}/print.jsonl"));
    let rewind = command()
        .args(["-p", "--rewind-files", &ids[0], "--resume"])
        .arg(&fork)
        .output()
        .unwrap();
    assert!(rewind.status.success(), "{}", text(&rewind).1);
    assert!(state.join(format!("{}.json", ids[0])).exists());

    let mut branch = ids[..100].to_vec();
    branch.push(ids[101].clone());
    publish(&branch);
    assert!(!state.join(format!("{}.json", ids[0])).exists());
}
