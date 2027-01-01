use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;

use noa_code_core::{Block, Message, Provider, Role, StopReason, ToolOutput};
use serde_json::{Value, json};

use super::{config, text};
use crate::MessageLog;
use crate::session::*;

#[test]
fn failed_resume_updates_discard_only_the_uncommitted_tail_before_retry() {
    for operation in ["color", "goal", "copy"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut journal = Session::create(&path, config(dir.path()))
            .unwrap()
            .into_journal();
        journal.set_goal(Some("Keep this goal")).unwrap();
        drop(journal);
        let mut resume = SessionResume::open(&path).unwrap();
        resume.rename("Committed").unwrap();
        let prefix = std::fs::read(&path).unwrap();
        let mut writer = std::mem::replace(&mut *resume.file, std::fs::File::open(&path).unwrap());
        let result = match operation {
            "color" => resume.set_color(Some("blue")),
            "goal" => resume.clear_goal(),
            _ => resume.prepare_background_copy("Copy", None),
        };
        assert!(result.is_err());
        assert_eq!(resume.snapshot().name.as_deref(), Some("Committed"));
        assert_eq!(
            resume.snapshot().context.goal.as_deref(),
            Some("Keep this goal")
        );
        assert!(resume.snapshot().context.color.is_none());
        if operation == "goal" {
            writer.write_all(b"{\"session_goal\":null}\n").unwrap();
        } else {
            writer.write_all(b"{\"partial\":").unwrap();
        }
        *resume.file = writer;
        if operation == "goal" {
            drop(resume.activate().unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), prefix);
            assert_eq!(
                Session::read(&path).unwrap().context.goal.as_deref(),
                Some("Keep this goal")
            );
            continue;
        }
        resume.select_model("new-model", "low").unwrap();
        drop(resume.activate().unwrap());
        let bytes = std::fs::read(&path).unwrap();
        let suffix = bytes.strip_prefix(prefix.as_slice()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(suffix).unwrap(),
            json!({"model_selection":{"model":"new-model","effort":"low"}})
        );
        let saved = Session::read(&path).unwrap();
        assert_eq!(saved.config.model, "new-model");
        assert_eq!(saved.name.as_deref(), Some("Committed"));
    }
}

#[test]
fn recovering_a_removed_worktree_updates_the_directory_and_binding_together() {
    let workspace = tempfile::tempdir().unwrap();
    let origin = workspace.path().canonicalize().unwrap();
    let checkout = origin.join("worktree");
    std::fs::create_dir(&checkout).unwrap();
    let transcript = origin.join("session.jsonl");
    let mut journal = Session::create(
        &transcript,
        SessionConfig {
            cwd: checkout.clone(),
            provider: "anthropic".into(),
            model: "mock".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Original context".into(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    let binding = SessionWorktree {
        origin: origin.clone(),
        root: checkout.clone(),
        name: Some("saved checkout".into()),
        origin_identity: "original".into(),
        root_identity: "checkout".into(),
        initial_head: None,
    };
    journal.bind_worktree(binding.clone(), None).unwrap();
    journal
        .append(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("Original message".into())],
            },
            None,
        )
        .unwrap();
    let before = std::fs::read(&transcript).unwrap();
    assert!(
        journal
            .recover_working_directory(&origin, "New context")
            .is_err()
    );
    assert_eq!(journal.context().worktree.as_ref(), Some(&binding));
    assert_eq!(std::fs::read(&transcript).unwrap(), before);

    std::fs::rename(&checkout, origin.join("removed")).unwrap();
    journal
        .recover_working_directory(&origin, "New context")
        .unwrap();
    assert!(journal.context().worktree.is_none());
    drop(journal);
    let bytes = std::fs::read(&transcript).unwrap();
    let tail = bytes.strip_prefix(before.as_slice()).unwrap();
    let record: Value = serde_json::from_slice(tail).unwrap();
    assert!(record.get("session_worktree").unwrap().is_null());
    assert_eq!(record["working_directory"]["cwd"], json!(origin));
    let saved = Session::read(&transcript).unwrap();
    assert_eq!(saved.config.cwd, origin);
    assert_eq!(saved.config.system, "New context");
    assert!(saved.context.worktree.is_none());
    assert_eq!(
        saved.messages[0].blocks,
        [Block::Text("Original message".into())]
    );
    assert_eq!(Session::inspect(&transcript).unwrap().cwd, origin);
}

#[test]
fn private_session_replays_opaque_blocks_and_discards_only_a_torn_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut session = Session::create(
        &path,
        SessionConfig {
            cwd: dir.path().into(),
            provider: "anthropic".into(),
            model: "mock".into(),
            effort: "high".into(),
            permissions: "read-only".into(),
            compaction: true,
            system: "context".into(),
            agent: None,
        },
    )
    .unwrap();
    assert!(Session::open(&path).is_err());
    assert_eq!(Session::inspect(&path).unwrap().model, "mock");
    let message = Message {
        role: Role::Assistant,
        blocks: vec![
            Block::Opaque {
                provider: Provider::Anthropic,
                raw: json!({"type":"thinking","signature":"original"}),
            },
            Block::Text("done".into()),
        ],
    };
    session
        .append(&message, Some(&StopReason::EndTurn))
        .unwrap();
    session.complete("verified report").unwrap();
    drop(session);
    let prefix = std::fs::read(&path).unwrap();
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"incomplete")
        .unwrap();
    let session = Session::open(&path).unwrap();
    assert_eq!(session.messages, [message]);
    assert_eq!(session.completed_report.as_deref(), Some("verified report"));
    assert_eq!(session.config.model, "mock");
    assert_eq!(session.config.permissions, "read-only");
    assert_eq!(std::fs::read(&path).unwrap(), prefix);
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o077,
        0
    );
}

#[test]
fn an_interruption_checkpoint_is_available_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("interrupted.jsonl");
    let mut session = Session::create(
        &path,
        SessionConfig {
            cwd: dir.path().into(),
            provider: "anthropic".into(),
            model: "mock".into(),
            effort: "high".into(),
            permissions: "read-only".into(),
            compaction: true,
            system: "context".into(),
            agent: None,
        },
    )
    .unwrap();
    let message = Message {
        role: Role::User,
        blocks: vec![Block::Text("task".into())],
    };
    session.append(&message, None).unwrap();
    session.interrupt().unwrap();
    drop(session);
    let saved = Session::open(&path).unwrap();
    assert_eq!(saved.stop, Some(StopReason::Interrupted));
    assert_eq!(saved.messages, [message]);
    assert!(saved.completed_report.is_none());
}

#[test]
fn termination_records_only_the_dispatched_bash_process_as_killed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("terminated.jsonl");
    let mut live = Session::create(&path, config(dir.path())).unwrap();
    live.append(&text(Role::User, "Run the batch"), None)
        .unwrap();
    let batch = Message {
        role: Role::Assistant,
        blocks: ["completed", "running", "queued"]
            .map(|id| Block::ToolCall {
                id: id.into(),
                name: "bash".into(),
                input: json!({"command":"printf fixture"}),
            })
            .to_vec(),
    };
    live.begin_tool_batch(&batch).unwrap();
    live.dispatch_tools(&[0]).unwrap();
    live.record_tool_result(0, &ToolOutput::ok("Done")).unwrap();
    live.dispatch_tools(&[1]).unwrap();
    drop(live);
    let prefix = std::fs::read(&path).unwrap();
    SessionResume::open(&path)
        .unwrap()
        .record_termination(true)
        .unwrap();
    assert!(std::fs::read(&path).unwrap().starts_with(&prefix));
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.stop, Some(StopReason::Interrupted));
    assert!(saved.sigterm_transcript_millis.is_some());
    assert!(saved.completed_report.is_none());
    assert_eq!(saved.messages[1], batch);
    assert_eq!(
        saved.messages[2].blocks,
        [
            Block::ToolResult {
                call_id: "completed".into(),
                content: "Done".into(),
                parts: Vec::new(),
                is_error: false
            },
            Block::ToolResult {
                call_id: "running".into(),
                content: "Bash command killed by SIGTERM.".into(),
                parts: Vec::new(),
                is_error: true,
            },
            Block::ToolResult {
                call_id: "queued".into(),
                content: "Tool call was not started.".into(),
                parts: Vec::new(),
                is_error: true,
            },
        ]
    );
    let mut resumed = Session::open(&path).unwrap();
    resumed
        .append(&text(Role::User, "Continue the task"), None)
        .unwrap();
    resumed.interrupt().unwrap();
    drop(resumed);
    let saved = Session::read(&path).unwrap();
    assert_eq!(saved.stop, Some(StopReason::Interrupted));
    assert_eq!(saved.sigterm_transcript_millis, None);
}

#[test]
fn live_fork_keeps_the_captured_prefix_when_the_source_continues() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.jsonl");
    let copy = dir.path().join("fork.jsonl");
    let mut live = Session::create(&path, config(dir.path())).unwrap();
    let first = text(Role::User, "first question");
    live.append(&first, None).unwrap();
    let source = SessionSource::open_live_fork(&path).unwrap();
    assert!(source.snapshot().in_use);

    let later = text(Role::Assistant, "the ongoing reply");
    live.append(&later, Some(&StopReason::EndTurn)).unwrap();
    drop(source.fork(&copy).unwrap());
    let fork = Session::read(&copy).unwrap();
    assert_eq!(fork.messages, std::slice::from_ref(&first));
    assert!(!fork.in_use);
    assert_eq!(Session::read(&path).unwrap().messages, [first, later]);
}

#[test]
fn reading_reports_a_session_in_use_and_leaves_a_torn_tail_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.jsonl");
    let mut live = Session::create(&path, config(dir.path())).unwrap();
    let task = text(Role::User, "task");
    live.append(&task, None).unwrap();
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"partial")
        .unwrap();
    let before = std::fs::read(&path).unwrap();

    let saved = Session::read(&path).unwrap();
    assert!(saved.in_use);
    assert_eq!(saved.messages, [task]);
    assert_eq!(saved.stop, None);
    assert_eq!(std::fs::read(&path).unwrap(), before);

    drop(live);
    assert!(!Session::read(&path).unwrap().in_use);
    assert!(Session::open(&path).is_ok());
}

#[test]
fn opening_a_session_held_by_another_process_explains_how_to_free_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held.jsonl");
    let live = Session::create(&path, config(dir.path())).unwrap();

    let error = SessionResume::open(&path).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert_eq!(error.to_string(), super::super::resume::SESSION_IN_USE);
    assert!(error.to_string().contains("/exit"));

    drop(live);
    assert!(Session::open(&path).is_ok());
}

#[test]
fn a_session_is_held_elsewhere_only_while_a_process_has_it_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held.jsonl");
    let live = Session::create(&path, config(dir.path())).unwrap();
    for wait_out_inherited in [true, false] {
        assert!(Session::held_elsewhere(&path, wait_out_inherited).unwrap());
    }

    let closing = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        drop(live);
    });
    assert!(!Session::held_elsewhere(&path, true).unwrap());
    closing.join().unwrap();

    let reader = SessionSource::open(&path).unwrap();
    assert!(!Session::held_elsewhere(&path, false).unwrap());
    drop(reader);
    assert!(Session::open(&path).is_ok());
    assert!(Session::held_elsewhere(&dir.path().join("missing.jsonl"), false).is_err());
}

#[test]
fn a_fork_source_holds_a_shared_lock_and_accepts_read_only_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.jsonl");
    let mut live = Session::create(&path, config(dir.path())).unwrap();
    live.append(&text(Role::Assistant, "done"), Some(&StopReason::EndTurn))
        .unwrap();
    live.complete("report").unwrap();
    assert_eq!(
        SessionSource::open(&path).err().unwrap().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(live);

    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b" { \"completed_report\" : \"report\", \"extra\" : 1 }\r\n")
        .unwrap();
    let source = SessionSource::open(&path).unwrap();
    assert_eq!(
        Session::open(&path).err().unwrap().kind(),
        io::ErrorKind::WouldBlock
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
    let other_reader = SessionSource::open(&path).unwrap();
    assert_eq!(
        other_reader.snapshot().completed_report.as_deref(),
        Some("report")
    );

    let copy = dir.path().join("copy.jsonl");
    let mut forked = source.fork(&copy).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), std::fs::read(&path).unwrap());
    assert_eq!(
        Session::open(&copy).err().unwrap().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        std::fs::metadata(&copy).unwrap().permissions().mode() & 0o077,
        0
    );
    forked.append(&text(Role::User, "next"), None).unwrap();
    assert_ne!(std::fs::read(&copy).unwrap(), std::fs::read(&path).unwrap());
}

#[test]
fn a_failed_copy_leaves_no_partial_file_and_can_be_retried() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("source.jsonl");
    drop(Session::create(&path, config(dir.path())).unwrap());
    let source = SessionSource::open(&path).unwrap();
    let original = std::fs::read(&path).unwrap();
    let copy = dir.path().join("copy.jsonl");
    std::fs::write(&path, &original[..original.len() / 2]).unwrap();
    assert_eq!(
        source.fork(&copy).err().unwrap().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert!(!copy.exists());

    std::fs::write(&path, &original).unwrap();
    SessionSource::open(&path).unwrap().fork(&copy).unwrap();
    assert_eq!(std::fs::read(copy).unwrap(), original);
}

#[test]
fn switching_the_journal_redirects_appends_only_after_the_copy_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.jsonl");
    let copy = dir.path().join("fork.jsonl");
    let first = text(Role::Assistant, "first");
    let config = config(dir.path());
    let mut original = Session::create(&path, config.clone()).unwrap();
    original.append(&first, Some(&StopReason::EndTurn)).unwrap();
    original.complete("first report").unwrap();
    drop(original);

    let mut live = Session::open(&path).unwrap().into_journal();
    assert!(live.is_saved());
    let second = text(Role::User, "next");
    live.append(&second, None).unwrap();
    assert_eq!(
        live.save(&path, &config, &[]).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    live.interrupt().unwrap();
    let prefix = std::fs::read(&path).unwrap();
    live.save(&copy, &config, &[]).unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), prefix);

    let reopened = Session::open(&path).unwrap();
    assert_eq!(reopened.messages, [first, second]);
    assert_eq!(reopened.stop, Some(StopReason::Interrupted));
    assert!(Session::read(&copy).unwrap().in_use);
    let follow_up = text(Role::User, "only in the fork");
    live.append(&follow_up, None).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), prefix);
    assert_eq!(
        Session::read(&copy).unwrap().messages.last(),
        Some(&follow_up)
    );
}

#[test]
fn an_abandoned_resume_or_fork_source_frees_the_session_with_an_inherited_descriptor() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    drop(Session::create(&path, config(directory.path())).unwrap());

    let resume = SessionResume::open(&path).unwrap();
    let inherited = resume.file.try_clone().unwrap();
    drop(resume);
    let source = SessionSource::open(&path);
    drop(inherited);
    let source = source.map_err(|error| error.to_string());
    assert!(source.is_ok(), "{:?}", source.err());

    let source = source.unwrap();
    let inherited = source.contents.file().try_clone().unwrap();
    drop(source);
    let reopened = SessionResume::open(&path).map_err(|error| error.to_string());
    drop(inherited);
    assert!(reopened.is_ok(), "{:?}", reopened.err());
}

#[test]
fn a_new_session_stays_invisible_until_its_contents_are_complete() {
    use crate::session::new_session_file;
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("starting.jsonl");
    let complete = dir.path().join("complete.jsonl");
    drop(Session::create(&complete, config(dir.path())).unwrap());
    let contents = std::fs::read(&complete).unwrap();
    std::fs::remove_file(&complete).unwrap();

    let (file, during) = new_session_file(&path, |file| {
        let during = Session::read(&path).err().unwrap().kind();
        file.write_all(&contents)?;
        Ok(during)
    })
    .unwrap();

    assert_eq!(during, io::ErrorKind::NotFound);
    assert_eq!(std::fs::read(&path).unwrap(), contents);
    assert_eq!(Session::read(&path).unwrap().config.cwd, dir.path());
    assert!(noa_code_core::file_lock::held(&std::fs::File::open(&path).unwrap()).unwrap());
    drop(file);
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["starting.jsonl"]);
}
