use crate::support::cli::noa_code;
use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::workspace::Workspace;
use serde_json::Value;
use std::io::Write;
use std::process::Stdio;

#[test]
fn rewind_restores_the_conversation_before_a_prompt_and_keeps_the_original_transcript() {
    let workspace = Workspace::new();
    let server =
        FakeAnthropic::answering(&["First answer.", "Second answer.", "Replacement answer."]);
    let output = noa_code(
        Some(&server),
        &[
            "repl",
            "--plain",
            "--cwd",
            workspace.0.to_str().unwrap(),
            "--model",
            "sonnet",
        ],
        "first question\nsecond question\n/undo\n/rewind 1\nreplacement question\n/save rewound.jsonl\n/exit\n",
    );
    let (stdout, stderr) = text(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stdout.contains("1. second question") && stdout.contains("Conversation restored."),
        "{stdout}"
    );
    let requests = server.requests();
    let replaced = requests[2]["messages"].as_array().unwrap();
    assert_eq!(replaced.len(), 3);
    assert_eq!(replaced[1]["content"][0]["text"], "First answer.");
    assert_eq!(replaced[2]["content"][0]["text"], "replacement question");
    let path = workspace.path("rewound.jsonl");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("Second answer.")
    );
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(
        saved
            .task_inputs
            .iter()
            .filter_map(|entry| entry.as_ref().map(|task| task.text.as_str()))
            .collect::<Vec<_>>(),
        ["first question", "replacement question"]
    );
    assert_eq!(
        saved.completed_report.as_deref(),
        Some("Replacement answer.")
    );
}

#[test]
fn exiting_after_rewind_restores_the_original_conversation_on_resume() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let source = workspace.path("session.jsonl");
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("Original request.".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Original answer.".into())],
        },
    ];
    let mut session = Session::save(
        &source,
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
        &messages,
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    session.complete("Original answer.").unwrap();
    drop(session);
    let resume = |input: &[u8]| {
        let mut child = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "test-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("XDG_STATE_HOME", &workspace.0)
            .args(["--plain", "--resume"])
            .arg(&source)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        output
    };
    let original = std::fs::read(&source).unwrap();
    let rewound = resume(b"/rewind 1\n/export rewound.md\n/exit\n");
    assert!(text(&rewound).0.contains("Conversation restored."));
    let rewound_export = std::fs::read_to_string(workspace.path("rewound.md")).unwrap();
    assert!(!rewound_export.contains("Original answer."));
    assert_eq!(std::fs::read(&source).unwrap(), original);
    resume(b"/export resumed.md\n/exit\n");
    let resumed_export = std::fs::read_to_string(workspace.path("resumed.md")).unwrap();
    assert!(resumed_export.contains("Original answer."));
}

#[test]
fn rewind_summaries_keep_the_unselected_messages_and_survive_resume() {
    let workspace = Workspace::new();
    let cwd = workspace.0.to_str().unwrap();
    let journal = workspace.path("partial.jsonl");
    let session = journal.to_str().unwrap();
    let server = FakeAnthropic::answering(&[
        "First reply.",
        "Middle reply.",
        "Last reply.",
        "First summary.",
        "Last summary.",
        "Continued.",
    ]);
    let original = noa_code(
        Some(&server),
        &["repl", "--plain", "--cwd", cwd, "--model", "sonnet"],
        "first task\nmiddle task\nlast task\n/save partial.jsonl\n/exit\n",
    );
    assert!(original.status.success(), "{}", text(&original).1);
    let prefix = std::fs::read(&journal).unwrap();
    let summarized = noa_code(
        Some(&server),
        &["repl", "--plain", "--cwd", cwd, "--resume", session],
        "/rewind 2 up preserve the first result\n/rewind 1 from preserve the last result\n/exit\n",
    );
    assert!(summarized.status.success(), "{}", text(&summarized).1);
    assert_eq!(
        text(&summarized)
            .0
            .matches("Summarized conversation.")
            .count(),
        2
    );
    assert!(std::fs::read(&journal).unwrap().starts_with(&prefix));
    let saved = noa_code_agent::Session::read(&journal).unwrap();
    assert_eq!(saved.messages.len(), 6);

    let continued = noa_code(
        Some(&server),
        &["-p", "--cwd", cwd, "--resume", session, "follow-up"],
        "",
    );
    assert!(continued.status.success(), "{}", text(&continued).1);
    assert_eq!(text(&continued).0, "Continued.\n");
    let requests = server.requests();
    for (request, focus, selected, excluded) in [
        (
            &requests[3],
            "preserve the first result",
            "First reply.",
            "Last reply.",
        ),
        (
            &requests[4],
            "preserve the last result",
            "Last reply.",
            "First reply.",
        ),
    ] {
        assert!(request["tools"].as_array().unwrap().is_empty());
        let input = user_texts(request);
        let summary: Value = serde_json::from_str(&input[0]).unwrap();
        assert_eq!(summary["focus"], focus);
        let recent = summary["recent_conversation"].to_string();
        assert!(recent.contains(selected));
        assert!(!recent.contains(excluded) && !recent.contains("Middle reply."));
    }
    let follow_up = user_texts(&requests[5]);
    assert_eq!(follow_up.len(), 4);
    assert!(follow_up[0].ends_with("First summary."));
    assert_eq!(follow_up[1], "middle task");
    assert!(follow_up[2].ends_with("Last summary."));
    assert_eq!(follow_up[3], "follow-up");
    assert_eq!(
        requests[5]["messages"][2]["content"][0]["text"],
        "Middle reply."
    );
}
