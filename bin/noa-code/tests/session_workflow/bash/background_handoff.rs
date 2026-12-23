use super::support::BASH_FIXTURE_ID;
use super::support::bash_fixture_output;
use super::support::bash_process_fixture;
use super::support::bash_process_fixture_observed;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn background_worker_receives_a_running_bash_without_restarting_it() {
    use noa_code_agent::{Session, SessionAgent, SessionConfig, SessionResume};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "9b6f6c55-2bb8-4f4c-8a37-26e8e557416f";
    let run = "a035de6f-3a19-4fca-a67a-c1ab5978ff41";
    let stopped_id = "a32f9d43-5641-4587-952e-4367312d90de";
    let agent_id = "bbc66295-b5eb-4446-99a7-46075f74ce4e";
    let child_id = "712f74de-8f75-45d4-97fc-e022273bcdee";
    let owned_id = "aa0fa274-9025-4b2a-8691-d4cc60081317";
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Noa Test",
        "-c",
        "user.email=noa@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "before handoff",
    ]);
    workspace.git(&["init", "-q", "--bare", "handoff.git"]);
    let git_head = || {
        let result = Command::new("git")
            .current_dir(&workspace.0)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", text(&result).1);
        text(&result).0.trim().to_owned()
    };
    let before = git_head();
    let (repository, observation) = git_observation(&workspace, &before);
    let (bash, owner, directory) = bash_process_fixture_observed(
        &state,
        &workspace.0,
        BASH_FIXTURE_ID,
        "set -e; printf '%s\n' \"$$\" >> started; while [ ! -e release ]; do sleep 0.02; done;
        git -c user.name='Noa Test' -c user.email=noa@example.invalid commit --allow-empty -qm carried;
        git push -q ./handoff.git HEAD:refs/heads/carried; printf 'carried-output\n'",
        Some(observation),
    );
    let (stoppable, stop_owner, stop_directory) = bash_process_fixture(
        &state,
        &workspace.0,
        stopped_id,
        "touch stoppable-started; while [ ! -e never-created ]; do sleep 0.02; done",
    );
    let (mut owned, owned_lease, owned_directory) = bash_process_fixture(
        &state,
        &workspace.0,
        owned_id,
        "printf '%s\n' \"$$\" >> owned-started; while [ ! -e never-created ]; do sleep .02; done",
    );
    let transcript = state.path("foreground.jsonl");
    drop(
        Session::save(
            &transcript,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-opus-4-6".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Test fixture".into(),
                agent: None,
            },
            &[Message {
                role: Role::User,
                blocks: vec![Block::Text("start a command".into())],
            }],
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let session = SessionResume::open(&transcript).unwrap();
    let identity = session.storage_identity().unwrap();
    let agents = state.path(&format!("noa-code/subagents/{identity}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&agents)
        .unwrap();
    let mut child_config = session.snapshot().config.clone();
    child_config.agent = Some(SessionAgent {
        name: "general-purpose".into(),
        tools: Some(Vec::new()),
        disallowed_tools: Vec::new(),
    });
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run_dir = job.join(format!("run-{run}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run_dir)
        .unwrap();
    seed_carried_subagents(&agents, &child_config, [agent_id, child_id]);
    save_json(
        &run_dir.join("carried-agents"),
        json!([
            {"id":child_id,"description":"Resume the child","type":"general-purpose","ancestors":[agent_id]},
            {"id":agent_id,"description":"Resume the fixture","type":"general-purpose"},
        ]),
    );
    save_json(
        &job.join("job.json"),
        json!({"id":&id[..8],"sessionId":id,"kind":"background","transcript":transcript,"cwd":workspace.0}),
    );
    std::fs::write(job.join("current"), run).unwrap();
    for file in ["lock", "input", "diagnostics"] {
        std::fs::File::create(run_dir.join(file)).unwrap();
    }
    save_json(
        &run_dir.join("carried-shells"),
        Value::Array(
            [
                (BASH_FIXTURE_ID, &directory, json!([])),
                (stopped_id, &stop_directory, json!([])),
                (owned_id, &owned_directory, json!([agent_id, child_id])),
            ]
            .into_iter()
            .map(|(id, dir, ancestors)| {
                json!({
                    "id":id, "process":dir.file_name().unwrap().to_str().unwrap(),
                    "output":bash_fixture_output(&state, id).as_os_str().as_bytes(),
                    "ancestors":ancestors,
                })
            })
            .collect(),
        ),
    );
    let wait = |stage: &str, condition: &mut dyn FnMut() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "{stage}\n{}\n{}",
                std::fs::read_to_string(run_dir.join("diagnostics")).unwrap_or_default(),
                std::fs::read_to_string(run_dir.join("output")).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    wait("Bash starts", &mut || workspace.path("started").is_file());
    wait("Stoppable Bash starts", &mut || {
        workspace.path("stoppable-started").is_file()
    });
    wait("The nested agent's Bash starts", &mut || {
        workspace.path("owned-started").is_file()
    });
    let original_pid = std::fs::read_to_string(workspace.path("started")).unwrap();
    let owned_pid = std::fs::read_to_string(workspace.path("owned-started")).unwrap();
    let command = || offline_command(&state, &workspace);
    let log = run_dir.join("output");
    let mut destination = command()
        .args([
            "background-worker",
            id,
            run,
            "--source-identity",
            &identity,
            "--",
            "--bg",
            "--resume",
            transcript.to_str().unwrap(),
            "--trust-project-instructions",
        ])
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::fs::File::create(run_dir.join("diagnostics")).unwrap())
        .spawn()
        .unwrap();
    wait("Destination acquires the lease", &mut || {
        run_dir.join("worker").is_file()
    });
    drop(owner);
    drop(stop_owner);
    drop(owned_lease);
    drop(session);
    let send = |input: &str| {
        let mut spool = std::fs::OpenOptions::new()
            .append(true)
            .open(run_dir.join("input"))
            .unwrap();
        writeln!(
            spool,
            "{}",
            json!({"type":"user","message":{"role":"user","content":input}})
        )
        .unwrap();
    };
    let frames = || {
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .collect::<Vec<_>>()
    };
    wait("Destination lists Bash", &mut || {
        started(&frames(), BASH_FIXTURE_ID)
    });
    let recorded = run_dir
        .join("bash-workers")
        .join(directory.file_name().unwrap())
        .metadata()
        .expect("the receiving run records the Bash worker's lock");
    let worker = directory.join("worker.lock").metadata().unwrap();
    assert_eq!(
        (recorded.dev(), recorded.ino()),
        (worker.dev(), worker.ino())
    );
    wait("Destination starts the carried subagent", &mut || {
        started(&frames(), agent_id)
    });
    wait(
        "Destination starts the nested subagent under its original parent",
        &mut || started_under_its_parent(frames(), agent_id, child_id),
    );
    wait(
        "Destination attaches the Bash to the nested agent",
        &mut || {
            frames().iter().any(|frame| {
                frame["subtype"] == "task_started"
                    && frame["task_id"] == owned_id
                    && frame["parent_task_id"] == child_id
            })
        },
    );
    for id in [agent_id, child_id] {
        wait("Destination reports the subagent model result", &mut || {
            notified(&frames(), id)
        });
        send(&format!("/tasks show {id}"));
        wait("The carried subagent reaches the model", &mut || {
            reports_the_model_failure(&frames(), id)
        });
        let resumed = Session::read(&agents.join(format!("agent-{id}.jsonl"))).unwrap();
        assert_eq!(resumed.messages.len(), 1);
    }
    wait("The nested agent's original process exits", &mut || {
        owned.try_wait().unwrap().is_some()
    });
    assert!(owned.wait_with_output().unwrap().status.success());
    wait(
        "When the nested agent fails, its Bash is stopped",
        &mut || stopped(&frames(), owned_id),
    );
    assert_eq!(
        std::fs::read_to_string(workspace.path("owned-started")).unwrap(),
        owned_pid
    );
    std::fs::write(workspace.path("release"), "").unwrap();
    assert!(bash.wait_with_output().unwrap().status.success());
    let completed = |frame: &&Value| {
        frame["subtype"] == "task_notification" && frame["task_id"] == BASH_FIXTURE_ID
    };
    wait("Destination emits completion", &mut || {
        frames()
            .iter()
            .filter(completed)
            .any(|frame| frame["status"] == "completed")
    });
    assert_eq!(frames().iter().filter(completed).count(), 1);
    let head = git_head();
    assert_ne!(before, head);
    let history: Value = serde_json::from_slice(
        &std::fs::read(state.path(&format!("noa-code/git-history/{identity}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(history["created"][&repository], json!([head]));
    assert_eq!(history["pushed"][&repository], json!([head]));
    assert_eq!(
        std::fs::read_to_string(workspace.path("started")).unwrap(),
        original_pid
    );
    assert_eq!(
        std::fs::read_to_string(bash_fixture_output(&state, BASH_FIXTURE_ID)).unwrap(),
        "carried-output\n"
    );
    send(&format!("/tasks stop {stopped_id}"));
    wait("Destination stops Bash by its original ID", &mut || {
        stopped(&frames(), stopped_id)
    });
    wait("Bash process closes", &mut || !stop_directory.exists());
    assert!(stoppable.wait_with_output().unwrap().status.success());
    assert!(
        command()
            .args(["stop", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    destination.wait().unwrap();
}

fn git_observation(workspace: &Workspace, before: &str) -> (String, Value) {
    let meta = workspace.path(".git").metadata().unwrap();
    let created = meta
        .created()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let repository = format!("{:x}:{:x}:{:x}", meta.dev(), meta.ino(), created.as_nanos());
    let repo_record = json!({"identity":repository});
    let observation = json!({
        "heads":[{
            "directory":workspace.0.as_os_str().as_bytes(),"repository":repo_record,"head":before,
            "reflog":[format!("{before}\tcommit (initial): before handoff").as_bytes()],
        }],
        "pushes":{"repositories":[[workspace.0.as_os_str().as_bytes(),repo_record]]},
    });
    (repository, observation)
}

fn save_json(path: &Path, value: Value) {
    serde_json::to_writer(std::fs::File::create(path).unwrap(), &value).unwrap()
}

fn seed_carried_subagents(
    agents: &Path,
    child_config: &noa_code_agent::SessionConfig,
    [agent_id, child_id]: [&str; 2],
) {
    use noa_code_agent::{MessageLog, Session};
    use noa_code_core::{Block, Message, Role, StopReason};
    use noa_code_tools::{PermissionMode, PermissionRules, ProtectedPaths};

    for (id, ancestors) in [(agent_id, json!([])), (child_id, json!([agent_id]))] {
        let mut child = Session::create(
            &agents.join(format!("agent-{id}.jsonl")),
            child_config.clone(),
        )
        .unwrap()
        .into_journal();
        child
            .append(
                &Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Complete the original task".into())],
                },
                Some(&StopReason::Continue),
            )
            .unwrap();
        child.pause_turn(1).unwrap();
        let metadata = agents.join(format!("agent-{id}.json"));
        save_json(
            &metadata,
            json!({
                "version":1,"ancestors":ancestors,"max_turns":2,
                "policy":PermissionRules::default().subagent_policy(PermissionMode::WorkspaceWrite, &ProtectedPaths::default()),
            }),
        );
        std::fs::set_permissions(metadata, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn notified(frames: &[Value], task_id: &str) -> bool {
    frames
        .iter()
        .any(|frame| frame["subtype"] == "task_notification" && frame["task_id"] == task_id)
}

fn stopped(frames: &[Value], task_id: &str) -> bool {
    frames.iter().any(|frame| {
        frame["subtype"] == "task_notification"
            && frame["task_id"] == task_id
            && frame["status"] == "stopped"
    })
}

fn started(frames: &[Value], task_id: &str) -> bool {
    frames
        .iter()
        .any(|frame| frame["subtype"] == "task_started" && frame["task_id"] == task_id)
}

fn reports_the_model_failure(frames: &[Value], id: &str) -> bool {
    frames.iter().any(|frame| {
        frame["result"]
            .as_str()
            .is_some_and(|report| report.contains(id) && report.contains("cannot build request"))
    })
}

fn started_under_its_parent(frames: Vec<Value>, agent_id: &str, child_id: &str) -> bool {
    let starts = frames
        .into_iter()
        .filter(|frame| frame["subtype"] == "task_started")
        .collect::<Vec<_>>();
    let parent = starts.iter().position(|frame| frame["task_id"] == agent_id);
    let child = starts.iter().position(|frame| {
        frame["task_id"] == child_id
            && frame["parent_task_id"] == agent_id
            && frame["spawn_depth"] == 2
    });
    parent
        .zip(child)
        .is_some_and(|(parent, child)| parent < child)
}
