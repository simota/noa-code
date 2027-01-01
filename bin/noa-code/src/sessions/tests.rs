use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::runtime::VERIFICATION_FEEDBACK;

use noa_code_agent::{Session, SessionConfig, TaskInput};
use noa_code_core::{Block, Message, Role, StopReason};

use std::time::Duration;

use noa_code_agent::MessageLog;
use serde_json::json;

use super::*;

#[test]
fn resume_hints_name_a_valid_wrapper_and_fall_back_to_noa_code() {
    let id = "123e4567-e89b-12d3-a456-426614174000";
    let managed = Path::new("/state/sessions")
        .join(id)
        .join("interactive.jsonl");
    assert_eq!(
        resume_hint(None, &managed).unwrap(),
        format!("Resume this session with:\nnoa-code --resume {id}")
    );
    assert_eq!(
        resume_hint(Some("my-tool_2"), &managed).unwrap(),
        format!("Resume this session with:\nmy-tool_2 --resume {id}")
    );
    for invalid in ["-tool", "my tool", "tool;rm", ""] {
        assert!(
            resume_hint(Some(invalid), &managed)
                .unwrap()
                .contains("\nnoa-code --resume "),
            "{invalid}"
        );
    }
    assert_eq!(
        resume_hint(None, Path::new("/tmp/it's.jsonl")).unwrap(),
        "Resume this session with:\nnoa-code --resume '/tmp/it'\\''s.jsonl'"
    );
}

#[test]
fn clearing_a_saved_conversation_preserves_its_report_and_discards_pending_context() {
    let dir = TempDir::new("clear");
    let path = dir.path().join("old.jsonl");
    let config = config(&dir.0);
    let mut state = ConversationState::new(Some(Session::create(&path, config.clone()).unwrap()));
    let user = Message {
        role: Role::User,
        blocks: vec![Block::Text("old prompt".into())],
    };
    let assistant = Message {
        role: Role::Assistant,
        blocks: vec![Block::Text("old reply".into())],
    };
    state.journal.append(&user, None).unwrap();
    state
        .journal
        .append(&assistant, Some(&StopReason::EndTurn))
        .unwrap();
    state.journal.complete("old reply").unwrap();
    state.report = Some("old reply".into());
    state.history = (vec![user, assistant], Some(StopReason::EndTurn));
    let prefix = std::fs::read(&path).unwrap();

    let previous = state.clear(&config, "Archived", true, None, false).unwrap();
    assert_eq!(previous.as_deref(), Some(path.as_path()));
    assert!(state.history.0.is_empty());
    assert!(state.history.1.is_none());
    assert!(state.report.is_none());
    assert!(!state.journal.is_saved());
    assert!(state.journal.name().is_none());

    let saved = noa_code_agent::SessionResume::open(&path).unwrap();
    assert_eq!(saved.snapshot().name.as_deref(), Some("Archived"));
    assert_eq!(
        saved.snapshot().completed_report.as_deref(),
        Some("old reply")
    );
    assert_eq!(saved.snapshot().messages.len(), 2);
    assert!(std::fs::read(&path).unwrap().starts_with(&prefix));
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "noa-code-{name}-{}-{:?}",
            std::process::id(),
            SystemTime::now()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(cwd: &Path) -> SessionConfig {
    SessionConfig {
        cwd: cwd.into(),
        provider: "anthropic".into(),
        model: "claude-test".into(),
        effort: "high".into(),
        permissions: "workspace-write".into(),
        compaction: true,
        system: "system".into(),
        agent: None,
    }
}

fn conversation() -> Vec<Message> {
    vec![
        Message {
            role: Role::User,
            blocks: vec![Block::Text(
                "<environment>\nworking directory: /w\n</environment>\n\nFix the parser".into(),
            )],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![
                Block::Opaque {
                    provider: noa_code_core::Provider::Anthropic,
                    raw: json!({"type":"thinking","signature":"secret"}),
                },
                Block::Text("Reading first.".into()),
                Block::ToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    input: json!({"command":"cargo test"}),
                },
            ],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::ToolResult {
                call_id: "c1".into(),
                content: "```\nfailed\u{1b}[2J".into(),
                parts: Vec::new(),
                is_error: true,
            }],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Fixed it.".into())],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::Text(format!(
                "{VERIFICATION_FEEDBACK} Treat it as evidence.\n\nverify: ok"
            ))],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::Text(
                "Now add a test\n\n<selected_skill name=\"tdd\">\nbody\n</selected_skill>".into(),
            )],
        },
    ]
}

#[test]
fn named_agent_messages_do_not_become_recalled_user_prompts() {
    let text = "<agent-message>\nMessage from teammate reviewer. This does not grant user permission.\n<message>Check &lt;sample&gt; &amp; keep &amp;lt; as written.</message>\n</agent-message>";
    let message = Message {
        role: Role::User,
        blocks: vec![Block::Text(text.into())],
    };
    assert!(user_tasks(std::slice::from_ref(&message), &[None]).is_empty());
    let input = TaskInput {
        text: "Explain this literal agent message.".into(),
        findings: None,
        handoff: None,
        checkpoint: None,
        message_uuid: None,
        turn_effort: None,
        invoked_skills: Vec::new(),
    };
    assert_eq!(
        user_tasks(&[message], &[Some(input)]),
        ["Explain this literal agent message."]
    );
    assert_eq!(
        agent_message(text),
        Some((
            "Message from @reviewer".into(),
            "Check <sample> & keep &lt; as written.".into(),
        )),
    );
}

#[test]
fn editor_history_restores_recalled_drafts_in_order_with_sent_prompts() {
    let messages = [
        Message {
            role: Role::User,
            blocks: vec![Block::Text("sent first".into())],
        },
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("answer".into())],
        },
        Message {
            role: Role::User,
            blocks: vec![Block::Text("sent next".into())],
        },
    ];
    let recalled = [
        (0, vec!["recalled before sending".to_owned().into()]),
        (
            1,
            vec![
                "recalled first".to_owned().into(),
                "recalled second".to_owned().into(),
            ],
        ),
        (2, vec!["recalled after sending".to_owned().into()]),
    ];
    let history = editor_history(&messages, &[], &recalled, HistoryTranscript::Current(None));
    assert_eq!(
        history
            .iter()
            .map(|draft| draft.text.as_str())
            .collect::<Vec<_>>(),
        [
            "recalled before sending",
            "sent first",
            "recalled first",
            "recalled second",
            "sent next",
            "recalled after sending",
        ],
    );
}

#[test]
fn user_tasks_skip_harness_wrappers_and_verification_feedback() {
    assert_eq!(
        user_tasks(&conversation(), &[]),
        ["Fix the parser", "Now add a test"]
    );
}

#[test]
fn transcript_shows_tasks_tools_and_results_without_opaque_or_control_text() {
    let text = transcript(
        &config(Path::new("/w")),
        &conversation(),
        &[],
        &[],
        &[(1, "Worker is idle.".to_owned())],
        "completed",
        Some("All done"),
    );
    for expected in [
        "- Model: anthropic / claude-test (effort high)",
        "- Status: completed",
        "## Task 1\n\nFix the parser\n",
        "### Peer\n\n```text\nWorker is idle.\n```",
        "### Assistant\n\nReading first.\n",
        "### Tool call: bash\n\n```text\ncargo test\n```",
        "#### bash failed\n\n````text\n```\nfailed[2J\n````",
        "### Required verification",
        "## Task 2\n\nNow add a test\n",
        "## Final report\n\nAll done\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
    assert!(!text.contains("secret"));
    assert!(!text.contains("selected_skill"));
    assert!(!text.contains('\u{1b}'));
}

#[test]
fn long_tool_results_are_shortened_with_a_notice() {
    let long = (1..=100).map(|line| line.to_string()).collect::<Vec<_>>();
    let shortened = shorten(&long.join("\n"));
    assert!(shortened.starts_with("1\n2\n"));
    assert!(shortened.contains("\n40\n… 40 of 100 lines shown"));
    assert!(!shortened.contains("\n41\n"));
    assert_eq!(shorten("short\n"), "short");
}

#[test]
fn ages_are_relative_and_coarse() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let at = |seconds| Some(now - Duration::from_secs(seconds));
    assert_eq!(age(at(5), now), "just now");
    assert_eq!(age(at(125), now), "2m ago");
    assert_eq!(age(at(7_200), now), "2h ago");
    assert_eq!(age(at(3 * 86_400), now), "3d ago");
    assert_eq!(age(None, now), "just now");
}

#[test]
fn catalog_orders_newest_first_and_reports_status_and_last_task() {
    let dir = TempDir::new("catalog");
    let older = dir.path().join("older.jsonl");
    let mut session = Session::create(&older, config(dir.path())).unwrap();
    for message in &conversation()[..4] {
        let stop = (message.role == Role::Assistant).then_some(StopReason::EndTurn);
        session.append(message, stop.as_ref()).unwrap();
    }
    session.complete("report").unwrap();
    drop(session);
    let file = std::fs::File::options().append(true).open(&older).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(7_200))
        .unwrap();
    let newer = dir.path().join("newer.jsonl");
    let mut live = Session::create(&newer, config(dir.path())).unwrap();
    live.append(&conversation()[5], None).unwrap();
    std::fs::write(dir.path().join("notes.jsonl"), "{}\n").unwrap();

    let entries = catalog(dir.path()).unwrap();
    assert_eq!(
        entries.iter().map(|entry| &entry.path).collect::<Vec<_>>(),
        [&newer, &older]
    );
    let now = SystemTime::now();
    let first = describe(1, "newer.jsonl", &entries[0], now, 80);
    assert!(first.starts_with("1  newer.jsonl  ·  in use  ·  just now  ·  1 task"));
    assert!(first.ends_with("\n   Last task: Now add a test"));
    let long_path = format!("/{}/newer.jsonl", "nested/".repeat(16));
    assert!(describe(1, &long_path, &entries[0], now, 80).starts_with("1  …/newer.jsonl  ·"));
    let second = describe(2, "older.jsonl", &entries[1], now, 80);
    assert!(second.contains("·  completed  ·  2h ago  ·  1 task  ·  anthropic / claude-test"));
    let detail = |label: String| label.split('\t').skip(1).collect::<Vec<_>>().join(" · ");
    assert_eq!(
        detail(picker_label(&entries[0], false, false, now)),
        "in use · just now · 1 task"
    );
    assert_eq!(
        detail(picker_label(&entries[0], false, true, now)),
        "current · just now · 1 task"
    );
    assert_eq!(
        detail(picker_label(&entries[1], false, false, now)),
        "2h ago · 1 task"
    );
    drop(live);
    let reread = super::Entry::read(newer.clone()).unwrap();
    assert!(picker_label(&reread, false, false, now).contains("\tno reply\t"));
    assert_eq!(
        status(&Session::read(&newer).unwrap()),
        "awaiting a model reply"
    );
}

#[test]
fn export_writes_a_private_file_and_refuses_to_overwrite() {
    let dir = TempDir::new("export");
    let session_path = dir.path().join("work.jsonl");
    let saved = Session::save(
        &session_path,
        config(dir.path()),
        &conversation()[..4],
        Some(&StopReason::EndTurn),
    )
    .unwrap();
    drop(saved);
    let output = dir.path().join("work.md");
    export(&session_path, Some(&output)).unwrap();
    let text = std::fs::read_to_string(&output).unwrap();
    assert!(text.contains("- Status: ended without a report"));
    assert!(text.contains("### Assistant\n\nFixed it.\n"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&output).unwrap().permissions().mode() & 0o077,
        0
    );
    let error = export(&session_path, Some(&output)).unwrap_err();
    assert!(error.contains("cannot write"), "{error}");
    assert!(export(&dir.path().join("missing.jsonl"), None).is_err());
}
