use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{DirBuilder, File};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{fs, io};

use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};

use super::job_spawn::saved_settings_override;
use super::peek::{permission_description, question_answer};
use super::workers::resolve_host_executable;
use super::*;
use crate::mcp::sdk::{Outbound, channel};
use crate::{managed_sessions, tui};

#[test]
fn background_restart_settings_keep_file_references_and_only_inline_read_restrictions() {
    let value = OsStr::new(
        r#"{"env":{"EXAMPLE_SETTING":"inline only"},"permissions":{
                "allow":["Read(./granted.txt)"],"ask":[" Read (./ask.txt) ","Bash"],
                "deny":["read(./denied.txt)","Write(./other.txt)"]}}"#,
    );
    let saved = saved_settings_override(value).unwrap().unwrap();
    let saved: Value = serde_json::from_str(saved.to_str().unwrap()).unwrap();
    assert_eq!(
        saved,
        json!({"permissions":{"ask":[" Read (./ask.txt) "],"deny":["read(./denied.txt)"]}})
    );
    let file = Path::new("settings-example.json");
    assert_eq!(
        saved_settings_override(file.as_os_str()).unwrap().unwrap(),
        std::path::absolute(file).unwrap().into_os_string()
    );
}

#[tokio::test]
async fn goal_worker_distinguishes_a_live_attachment_from_a_leftover_file() {
    let directory = noa_code_tools::tempdir().unwrap();
    let input = directory.path().join("input");
    assert!(!has_attachment(&input).unwrap());
    let attachment = directory.path().join("attachment");
    new_file(&attachment).unwrap();
    assert!(!has_attachment(&input).unwrap());
    let probe = FileLock::shared(File::open(&attachment).unwrap()).unwrap();
    assert!(!has_attachment(&input).unwrap());
    drop(probe);
    let lease = FileLock::exclusive(File::open(&attachment).unwrap()).unwrap();
    assert!(has_attachment(&input).unwrap());
    wait_for_goal_attachment(Some((&input, Instant::now())))
        .await
        .unwrap();
    drop(lease);
    assert!(!has_attachment(&input).unwrap());
}

#[test]
fn background_worker_waits_for_a_status_probe_and_runs_only_once() {
    use std::sync::mpsc;

    let directory = noa_code_tools::tempdir().unwrap();
    let path = directory.path().to_owned();
    let job = Job {
        directory: path.clone(),
        run: path,
    };
    new_file(&job.path("lock")).unwrap();
    let probe = FileLock::try_shared(File::open(job.path("lock")).unwrap()).unwrap();
    assert!(!job.active().unwrap());

    std::thread::scope(|scope| {
        let (started_tx, started_rx) = mpsc::channel();
        let (finish_tx, finish_rx) = mpsc::channel();
        let job = &job;
        let worker = scope.spawn(move || {
            job.run(move || {
                started_tx.send(()).unwrap();
                finish_rx.recv().unwrap();
                ExitCode::SUCCESS
            })
        });
        let during_probe = started_rx.recv_timeout(POLL * 2);
        drop(probe);
        assert_eq!(during_probe, Err(mpsc::RecvTimeoutError::Timeout));
        started_rx.recv_timeout(WORKER_STARTUP).unwrap();
        assert!(job.active().unwrap());
        let duplicate = job.run(|| panic!("a second worker entered the same run"));
        assert_eq!(duplicate.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        finish_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().unwrap(), ExitCode::SUCCESS);
    });

    assert!(!job.active().unwrap());
    let repeated = job.run(|| panic!("a finished run was started again"));
    assert_eq!(repeated.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
}

#[test]
fn attached_status_ignores_subagent_activity_when_its_worker_exits() {
    let directory = noa_code_tools::tempdir().unwrap();
    let run = directory.path();
    let job = Job {
        directory: run.to_owned(),
        run: run.to_owned(),
    };
    let worker = FileLock::try_exclusive(new_file(&job.path("lock")).unwrap()).unwrap();
    fs::write(job.path("activity"), "idle").unwrap();
    let attached = Attachment {
        input: Frames::new(new_file(&job.path("input")).unwrap()),
        output: Frames::new(new_file(&job.path("output")).unwrap()),
        answered: HashSet::new(),
        pending: VecDeque::new(),
        _lease: FileLock::exclusive(new_file(&job.path("attachment")).unwrap()).unwrap(),
        job,
    };
    assert!(matches!(
        attached.status().unwrap(),
        (AttachmentState::Idle, false)
    ));
    record_subagent_activity(run, true).unwrap();
    assert!(matches!(
        attached.status().unwrap(),
        (AttachmentState::Idle, true)
    ));
    fs::write(run.join("exit"), "failed\n").unwrap();
    drop(worker);
    assert!(matches!(
        attached.status().unwrap(),
        (AttachmentState::Error, false)
    ));
}

#[test]
fn clipboard_stash_accepts_more_than_two_mib_and_is_consumed_from_a_private_file() {
    let directory = noa_code_tools::tempdir().unwrap();
    let job = Job {
        directory: directory.path().to_owned(),
        run: directory.path().to_owned(),
    };
    let data = "AAAB".repeat(600_000);
    let encoded = json!({
        "text":"[Image #1]",
        "cursor":10,
        "receipt":"local-fixture",
        "images":[{"range":[0,10],"media_type":"image/png","data":data}],
    });
    let record = tui::StashRecord::read(&serde_json::to_vec(&encoded).unwrap()).unwrap();
    job.save_stash(&record).unwrap();
    let path = job.directory.join("prompt-stash.json");
    let metadata = path.metadata().unwrap();
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert!(metadata.len() > 2 * 1024 * 1024);
    let restored = job.take_stash().unwrap().unwrap().object();
    assert!(restored["images"][0]["data"].as_str() == Some(data.as_str()));
    assert!(job.take_stash().unwrap().is_none());
}

#[test]
fn attachment_rejects_an_answer_for_a_request_resolved_elsewhere() {
    let directory = noa_code_tools::tempdir().unwrap();
    let job = Job {
        directory: directory.path().to_owned(),
        run: directory.path().to_owned(),
    };
    let _worker = FileLock::try_exclusive(new_file(&job.path("lock")).unwrap()).unwrap();
    new_file(&job.path("input")).unwrap();
    let mut output = new_file(&job.path("output")).unwrap();
    for id in ["previous", "current"] {
        writeln!(
            output,
            "{}",
            json!({
                "type":"control_request","request_id":id,
                "request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}
            })
        )
        .unwrap();
    }
    let mut attached = Attachment {
        input: Frames::new(File::open(job.input_path()).unwrap()),
        output: Frames::new(File::open(job.path("output")).unwrap()),
        answered: HashSet::new(),
        pending: VecDeque::new(),
        _lease: FileLock::exclusive(new_file(&job.path("attachment")).unwrap()).unwrap(),
        job,
    };
    attached.poll().unwrap();
    assert_eq!(attached.pending_prompt().unwrap().0, "previous");
    attached
        .job
        .answer("previous", json!({"behavior":"deny"}))
        .unwrap();
    assert!(
        attached
            .submit("y", Some("previous"), false, false, None)
            .is_err()
    );
    assert_eq!(attached.pending_prompt().unwrap().0, "current");
    let input = fs::read_to_string(attached.job.input_path()).unwrap();
    assert_eq!(input.lines().count(), 1);
    assert!(attached.submit("/usage", None, false, true, None).is_err());
    attached
        .submit("y", Some("current"), false, false, None)
        .unwrap();
    let input = fs::read_to_string(attached.job.input_path()).unwrap();
    let answer: Value = serde_json::from_str(input.lines().last().unwrap()).unwrap();
    assert_eq!(answer["response"]["request_id"], "current");
    assert_eq!(answer["response"]["response"]["behavior"], "allow");
}

#[test]
fn attached_permission_comment_is_rejected_after_the_worker_withdraws_the_request() {
    let directory = noa_code_tools::tempdir().unwrap();
    let job = Job {
        directory: directory.path().to_owned(),
        run: directory.path().to_owned(),
    };
    let _worker = FileLock::try_exclusive(new_file(&job.path("lock")).unwrap()).unwrap();
    new_file(&job.path("input")).unwrap();
    let mut output = new_file(&job.path("output")).unwrap();
    let request = json!({"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}, (ATTACHED_PERMISSION):true});
    let published = PendingApproval::publish(directory.path(), "first", &request).unwrap();
    writeln!(
        output,
        "{}",
        json!({"type":"control_request","request_id":"first","request":request})
    )
    .unwrap();
    let mut attached = Attachment {
        input: Frames::new(File::open(job.input_path()).unwrap()),
        output: Frames::new(File::open(job.path("output")).unwrap()),
        answered: HashSet::new(),
        pending: VecDeque::new(),
        _lease: FileLock::exclusive(new_file(&job.path("attachment")).unwrap()).unwrap(),
        job,
    };
    attached.poll().unwrap();
    assert!(attached.pending_permission_supports_comments());
    drop(published);
    let _next = PendingApproval::publish(directory.path(), "next", &request).unwrap();
    let error = attached
        .submit_permission("first", true, Some("Original request only."))
        .unwrap_err();
    assert!(error.to_string().contains("pending permission changed"));
    assert_eq!(fs::read_to_string(attached.job.input_path()).unwrap(), "");
}

#[test]
fn background_wire_tracks_questions_and_permission_requests_until_resolved() {
    struct Workspace(PathBuf);
    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    let path = std::env::temp_dir().join(managed_sessions::random_session_id().unwrap());
    DirBuilder::new().mode(0o700).create(&path).unwrap();
    let workspace = Workspace(path);
    let job = Job {
        directory: workspace.0.clone(),
        run: workspace.0.clone(),
    };
    new_file(&job.path("job.json"))
        .unwrap()
        .write_all(b"{}")
        .unwrap();
    let mut output = Vec::new();
    let (_, mut wire) = channel();
    wire.set_background_approvals(Some(workspace.0.clone()));
    let question = json!({
        "questions":[{
            "question":"Which branch?", "header":"Branch", "multiSelect":false,
            "options":[{"label":"Main","description":""},{"label":"Preview","description":""}]
        }]
    });
    let (reply, mut received) = tokio::sync::oneshot::channel();
    wire.write(&mut output, Outbound::Request {
        id: "question".into(), request: json!({"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":question}), reply,
        permission: None,
    }).unwrap();
    let state = job.status(true).unwrap();
    assert_eq!(state["state"], "blocked");
    assert_eq!(state["status"], "waiting");
    assert_eq!(state["waitingFor"], "input needed");
    let (id, pending) = job.pending_approval().unwrap().unwrap();
    assert_eq!(id, "question");
    assert!(permission_description(&pending).contains("2. Preview"));
    let answer = question_answer(&pending["input"], "2").unwrap();
    assert_eq!(
        answer["updatedInput"]["answers"]["Which branch?"],
        "Preview"
    );
    wire.receive(&id, json!({"subtype":"success","response":answer}));
    assert_eq!(received.try_recv().unwrap().unwrap(), answer);
    assert_eq!(job.status(true).unwrap()["state"], "working");
    assert_eq!(
        question_answer(&question, "Use a new branch.").unwrap()["updatedInput"]["response"],
        "Use a new branch."
    );

    let (reply, _received) = tokio::sync::oneshot::channel();
    wire.write(
        &mut output,
        Outbound::Request {
            id: "tool".into(),
            request: json!({"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"pwd"}}),
            reply,
            permission: None,
        },
    )
    .unwrap();
    assert_eq!(job.status(true).unwrap()["waitingFor"], "permission prompt");
    wire.write(&mut output, Outbound::Cancel("tool".into()))
        .unwrap();
    assert!(job.pending_approval().unwrap().is_none());
}

#[test]
fn resolve_host_executable_honors_disable_bg_stable_path_on_macos() {
    let dir = noa_code_tools::tempdir().unwrap();
    let home = dir.path();
    let stable_bin = home.join(".local/share/claude/ClaudeCode.app/Contents/MacOS/claude");
    fs::create_dir_all(stable_bin.parent().unwrap()).unwrap();
    fs::write(&stable_bin, "#!/bin/sh\n").unwrap();
    let installed = home.join("versions/2.1.300");

    assert_eq!(
        resolve_host_executable(true, false, Some(home), &installed),
        stable_bin
    );
    assert_eq!(
        resolve_host_executable(true, true, Some(home), &installed),
        installed
    );
    assert_eq!(
        resolve_host_executable(false, false, Some(home), &installed),
        installed
    );
}

#[test]
fn a_finished_operation_frees_the_session_while_a_forked_child_still_holds_it() {
    let directory = noa_code_tools::tempdir().unwrap();
    let path = directory.path().to_owned();
    let job = Job {
        directory: path.clone(),
        run: path,
    };
    let operation = job.operation().unwrap();
    let child = crate::forked_child::ForkedChild::holding_descriptors();
    drop(operation);
    let relocked = FileLock::try_exclusive(File::open(&job.directory).unwrap());
    assert!(child.release().unwrap().success());
    relocked.unwrap();
}
