use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

const LEAD_ONLY_RULE: &str = "Bash(printf lead-only)";

#[test]
fn a_background_worker_reopens_the_same_team_and_wakes_an_idle_carried_teammate() {
    use noa_code_agent::{MessageLog, Session, SessionAgent, SessionConfig, SessionResume};
    use noa_code_core::{Block, Message, Role, StopReason};

    let state = Workspace::new();
    let cwd = Workspace::new();
    let config_dir = state.path("claude-config");
    let id = "81bb2dc3-83d4-4d3c-b562-ece5f8b5a874";
    let team_id = "de53b8c0-fccc-44e5-abcf-e8f5a4da81fa";
    let agent_id = "9a98b222-5e46-41e3-9174-fd2469510ce0";
    let working_id = "ad756bd1-845e-4f0e-a52b-c985e7e3f500";
    let planner_id = "b1da27cd-90d5-43a7-a760-b677a193cd4b";
    let run = "2dafd637-3563-44a0-8ada-2683f8c690bd";
    let name = "reviewer";
    let transcript = state.path("lead.jsonl");
    let user = |text: &str| Message {
        role: Role::User,
        blocks: vec![Block::Text(text.into())],
    };
    let config = SessionConfig {
        cwd: cwd.0.clone(),
        provider: "anthropic".into(),
        model: "claude-opus-4-6".into(),
        effort: "medium".into(),
        permissions: "default".into(),
        compaction: true,
        system: "fixture".into(),
        agent: None,
    };
    drop(
        Session::save(
            &transcript,
            config.clone(),
            &[user("Lead session")],
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let lead = SessionResume::open(&transcript).unwrap();
    let identity = lead.storage_identity().unwrap();
    drop(lead);
    let agents = state.path(&format!("noa-code/subagents/{identity}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&agents)
        .unwrap();
    let agent_transcript = agents.join(format!("agent-{agent_id}.jsonl"));
    let messages = vec![
        user("Review the first draft"),
        Message {
            role: Role::Assistant,
            blocks: vec![Block::Text("Ready for feedback".into())],
        },
    ];
    let teammate_config = SessionConfig {
        agent: Some(SessionAgent {
            name: "general-purpose".into(),
            tools: Some(Vec::new()),
            disallowed_tools: Vec::new(),
        }),
        ..config
    };
    let planner_transcript = agents.join(format!("agent-{planner_id}.jsonl"));
    drop(
        Session::save(
            &planner_transcript,
            teammate_config.clone(),
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    drop(
        Session::save(
            &agent_transcript,
            teammate_config.clone(),
            &messages,
            Some(&StopReason::EndTurn),
        )
        .unwrap(),
    );
    let working_transcript = agents.join(format!("agent-{working_id}.jsonl"));
    let mut journal = Session::create(&working_transcript, teammate_config)
        .unwrap()
        .into_journal();
    let working_prompt = user("Finish checking the draft");
    journal
        .append(&working_prompt, Some(&StopReason::Continue))
        .unwrap();
    journal.pause_turn(1).unwrap();
    drop(journal);

    save_teammate_policies(&agents, &cwd.0, [agent_id, working_id, planner_id]);
    let team_dir = config_dir.join(format!("teams/session-{}", &team_id[..8]));
    let board = config_dir.join(format!("tasks/session-{}", &team_id[..8]));
    for dir in [&team_dir, &board] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .unwrap();
    }
    let tasks = json!({"1":{"subject":"Original shared task","owner":name,"status":"in_progress"}});
    write_private_json(&board.join("tasks.json"), tasks.clone());
    let endpoint = team_dir.join("panes").join(agent_id);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&endpoint)
        .unwrap();
    write_private(&endpoint.join("name"), name);
    write_private(&endpoint.join("output"), "Already rendered in this pane.\n");
    let mut pane = noa_code_command(None, None)
        .arg("team-pane")
        .arg(&team_dir)
        .arg(agent_id)
        .stdin(Stdio::piped())
        .stdout(std::fs::File::create(state.path("pane-output")).unwrap())
        .spawn()
        .unwrap();
    let mut pane_input = pane.stdin.take().unwrap();
    let bin = state.path("terminal-bin");
    std::fs::create_dir(&bin).unwrap();
    let tmux = bin.join("tmux");
    noa_code_tools::subprocess::write_executable(
        &tmux,
        r#"#!/bin/sh
printf '%s\n' "$@" >> "${0%/*}/calls"
"#,
    )
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();

    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run_dir = job.join(format!("run-{run}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&run_dir)
        .unwrap();
    write_private_json(
        &job.join("job.json"),
        json!({"id":&id[..8],"sessionId":id,"kind":"background","transcript":transcript,"cwd":cwd.0}),
    );
    std::fs::write(job.join("current"), run).unwrap();
    for file in ["lock", "input"] {
        write_private(&run_dir.join(file), "");
    }
    write_private_json(
        &run_dir.join("carried-team"),
        json!({"session":team_id,"notices":[]}),
    );
    let approval = Message {
        role: Role::User,
        blocks: vec![Block::ModelContext(
            "The lead approved the API plan.".into(),
        )],
    };
    write_private_json(
        &run_dir.join("carried-agents"),
        carried_teammates([agent_id, working_id, planner_id], &approval),
    );
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &config_dir)
            .env("CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS", "1")
            .env("ANTHROPIC_API_KEY", "local-fixture")
            .env("ANTHROPIC_BASE_URL", "not a URL")
            .env("PATH", &path)
            .current_dir(&cwd.0);
        command
    };
    let output = run_dir.join("output");
    let diagnostics = run_dir.join("diagnostics");
    let mut worker = command()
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
            "--allowedTools",
            LEAD_ONLY_RULE,
        ])
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&output).unwrap())
        .stderr(std::fs::File::create(&diagnostics).unwrap())
        .spawn()
        .unwrap();
    let wait = |condition: &mut dyn FnMut() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "{}\n{}",
                std::fs::read_to_string(&output).unwrap(),
                std::fs::read_to_string(&diagnostics).unwrap()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    wait(&mut || {
        endpoint.join("ready").is_file()
            && std::fs::read_to_string(state.path("pane-output"))
                .unwrap()
                .contains("Already rendered in this pane.")
    });
    wait(&mut || {
        let roster = std::fs::read(team_dir.join("config.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        roster.is_some_and(|roster| {
            roster["leadSessionId"] == team_id
                && roster["members"].as_array().unwrap().iter().any(|member| {
                    member["agentId"] == agent_id
                        && member["name"] == name
                        && member["status"] == "idle"
                })
        })
    });
    let roster: Value =
        serde_json::from_slice(&std::fs::read(team_dir.join("config.json")).unwrap()).unwrap();
    let reviewer = roster["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["agentId"] == agent_id)
        .unwrap();
    assert_eq!(reviewer["tmuxPaneId"], "%84");
    assert!(pane.try_wait().unwrap().is_none());
    assert_pane_belongs_to_the_run(&endpoint, &run_dir);
    assert_eq!(Session::read(&agent_transcript).unwrap().messages, messages);
    wait(&mut || task_failed(&output, working_id));
    assert_eq!(
        Session::read(&working_transcript).unwrap().messages,
        [working_prompt]
    );
    wait(&mut || task_failed(&output, planner_id));
    let approved = Session::read(&planner_transcript).unwrap();
    assert_eq!(&approved.messages[..messages.len()], &messages);
    assert_eq!(&approved.messages[messages.len()..], &[approval]);
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(board.join("tasks.json")).unwrap()).unwrap(),
        tasks
    );
    let received = "Review the amended draft";
    writeln!(&mut pane_input, "{received}").unwrap();
    wait(&mut || task_failed(&output, agent_id));
    let saved = Session::read(&agent_transcript).unwrap();
    assert_eq!(&saved.messages[..messages.len()], &messages);
    assert!(
        saved.messages[messages.len()..]
            .iter()
            .flat_map(|message| &message.blocks)
            .any(|block| { matches!(block, Block::Text(text) if text.contains(received)) })
    );
    assert_eq!(
        std::fs::read_to_string(state.path("terminal-bin/calls")).unwrap(),
        "kill-pane\n-t\n%84\n"
    );
    assert!(!endpoint.exists());
    drop(pane_input);
    assert!(pane.wait().unwrap().success());
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    worker.wait().unwrap();
}

fn write_private(path: &Path, contents: &str) {
    std::fs::write(path, contents).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn write_private_json(path: &Path, value: Value) {
    write_private(path, &value.to_string());
}

fn save_teammate_policies(agents: &Path, cwd: &Path, [reviewer, checker, planner]: [&str; 3]) {
    use noa_code_tools::{ClaudePermissionMode, PermissionMode, PermissionRules, ProtectedPaths};

    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    let split_policy =
        rules.subagent_policy(PermissionMode::WorkspaceWrite, &ProtectedPaths::default());
    rules.add_cli_allow_rules(cwd, [LEAD_ONLY_RULE]).unwrap();
    let local_policy =
        rules.subagent_policy(PermissionMode::WorkspaceWrite, &ProtectedPaths::default());
    assert_ne!(local_policy, split_policy);
    for (id, name) in [
        (reviewer, "reviewer"),
        (checker, "checker"),
        (planner, "planner"),
    ] {
        write_private_json(
            &agents.join(format!("agent-{id}.json")),
            json!({
                "version":1,"name":name,"teammate":true,"ancestors":[],"max_turns":2,
                "policy":if id == reviewer { split_policy } else { local_policy },
            }),
        );
    }
}

fn carried_teammates(
    [reviewer, checker, planner]: [&str; 3],
    approval: &noa_code_core::Message,
) -> Value {
    json!([{
        "id":reviewer,"description":"Resume the reviewer","type":"general-purpose",
        "teammate":{"profile":null,"mode":"manual","idle":true,"pane":{
            "mode":"tmux","id":"%84","detached":false,
        }},
    },{
        "id":checker,"description":"Resume the checker","type":"general-purpose",
        "teammate":{"profile":null,"mode":"manual","idle":false},
    },{
        "id":planner,"description":"Resume the planner","type":"general-purpose",
        "teammate":{"profile":null,"mode":"reviewPlan","idle":false,"mail":{
            "messages":[],
            "prompts":[{
                "message":noa_code_agent::model_wire::encode_message(approval),
                "exit_plan":true,"receipt":null,
            }],
        }},
    }])
}

fn assert_pane_belongs_to_the_run(endpoint: &Path, run_dir: &Path) {
    let owner: Value =
        serde_json::from_slice(&std::fs::read(endpoint.join("run-owner")).unwrap()).unwrap();
    let run_lock = run_dir.join("lock");
    assert_eq!(owner["path"], json!(run_lock.as_os_str().as_bytes()));
    let lock = run_lock.metadata().unwrap();
    assert_eq!(owner["inode"], lock.ino());
    assert_eq!(
        std::fs::read_dir(run_dir.join("pane-clients"))
            .unwrap()
            .count(),
        1
    );
}

fn task_failed(output: &Path, task_id: &str) -> bool {
    std::fs::read_to_string(output)
        .unwrap()
        .lines()
        .any(|line| {
            serde_json::from_str::<Value>(line).is_ok_and(|row| {
                row["subtype"] == "task_notification"
                    && row["task_id"] == task_id
                    && row["status"] == "failed"
            })
        })
}
