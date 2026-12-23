use crate::support::cli::noa_code_command;
use crate::support::cli::private;
use crate::support::cli::text;
use crate::support::cli::user_texts;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Write;
use std::process::{Command, Output};

#[test]
fn configured_status_line_uses_the_tracked_gitlab_branch_and_merge_request() {
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "--allow-empty",
        "-m",
        "Start fixture",
    ]);
    workspace.git(&["switch", "-c", "review-local"]);
    workspace.git(&[
        "remote",
        "add",
        "company",
        "ssh://git@git.example.test/team/nested/app.git",
    ]);
    workspace.git(&["update-ref", "refs/remotes/company/review-remote", "HEAD"]);
    workspace.git(&["branch", "--set-upstream-to=company/review-remote"]);
    let commands = workspace.path("commands");
    std::fs::create_dir(&commands).unwrap();
    let fake = commands.join("glab");
    noa_code_tools::subprocess::write_executable(&fake, r#"#!/bin/sh
set -eu
[ "$*" = 'mr view --output json --repo https://git.example.test/team/nested/app -- review-remote' ]
printf '%s\n' '{"source_branch":"review-remote","state":"opened","web_url":"https://git.example.test/team/nested/app/-/merge_requests/71","detailed_merge_status":"mergeable","draft":false}'
"#).unwrap();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command",
            "command":r#"input=$(cat)
case "$input" in
  *'"pr":{'*'"kind":"mr"'*) printf 'MR STATUS FOUND\n' ;;
esac
printf '%s\n' "$input" > last-status.json"#
        }})
        .to_string(),
    )
    .unwrap();
    let path = std::env::join_paths(
        std::iter::once(commands).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("PATH", path)
        .env_remove("GH_HOST")
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[("MR STATUS FOUND", "/exit\r")],
        true,
    );
    assert!(result.status.success(), "{}", text(&result).1);
    let input: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("last-status.json")).unwrap())
            .unwrap();
    assert_eq!(
        input["pr"],
        json!({
            "kind":"mr", "number":71, "review_state":"approved",
            "url":"https://git.example.test/team/nested/app/-/merge_requests/71"
        })
    );
}

#[test]
fn configured_status_line_reports_elapsed_time_and_retains_it_on_resume() {
    let workspace = Workspace::new();
    let transcript = workspace.path("duration.jsonl");
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command", "refreshInterval":1,
            "command":r#"if test -e first.json; then
                cat > refreshed.json; printf 'DURATION REFRESHED\n';
            else
                cat > first.json; printf 'DURATION INITIAL\n';
            fi"#
        }})
        .to_string(),
    )
    .unwrap();
    let launch = |mode, steps: &[(&str, &str)]| {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        let result = terminal_sequence_with_stdout(
            command,
            &[
                "--trust-project-instructions",
                "--model",
                "claude-sonnet-5-5",
                mode,
                transcript.to_str().unwrap(),
            ],
            steps,
            true,
        );
        assert!(result.status.success(), "{}", text(&result).1);
    };
    let elapsed = |file| {
        let value: Value =
            serde_json::from_slice(&std::fs::read(workspace.path(file)).unwrap()).unwrap();
        value["cost"]["total_duration_ms"]
            .as_u64()
            .expect("elapsed session time")
    };
    launch("--session", &[("DURATION REFRESHED", "/exit\r")]);
    let initial = elapsed("first.json");
    let refreshed = elapsed("refreshed.json");
    assert!(refreshed >= initial + 900);
    let saved = noa_code_agent::Session::read(&transcript)
        .unwrap()
        .context
        .session_duration_ms;
    assert!(saved >= refreshed);
    let carried = saved + 60_000;
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .unwrap(),
        "{}",
        json!({"session_duration_ms":carried})
    )
    .unwrap();
    std::fs::remove_file(workspace.path("first.json")).unwrap();
    launch(
        "--resume",
        &[
            ("DURATION INITIAL", "/clear\r"),
            ("Started a new conversation.", ""),
            ("DURATION REFRESHED", "/exit\r"),
        ],
    );
    assert!(elapsed("first.json") >= carried);
    assert!(elapsed("refreshed.json") < carried);
}

#[test]
fn configured_status_line_reports_recorded_edit_totals_after_resume() {
    let workspace = Workspace::new();
    let transcript = workspace.path("edits.jsonl");
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command","command":"cat > status.json; printf 'EDIT TOTALS READY\\n'"
        }})
        .to_string(),
    )
    .unwrap();
    let session = noa_code_agent::Session::create(
        &transcript,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "high".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap();
    drop(session);
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap();
    let assistant = noa_code_agent::model_wire::encode_message(&noa_code_core::Message {
        role: noa_code_core::Role::Assistant,
        blocks: vec![noa_code_core::Block::ToolCall {
            id: "edit-1".into(),
            name: "edit".into(),
            input: json!({"path":"fixture.txt","old":"a","new":"b"}),
        }],
    });
    for record in [
        json!({"message":{"role":"user","blocks":[{"type":"text","text":"Update the fixture."}]}}),
        json!({"message":assistant,"stop":"tool_use","tracked_tool_batch":true}),
        json!({"tool_dispatch":[0]}),
        json!({"tool_result":{"index":0,"content":"updated fixture.txt","error":false,"line_changes":{"added":3,"removed":2}}}),
        json!({"tool_results_complete":true}),
        json!({"message":{"role":"assistant","blocks":[{"type":"text","text":"The fixture was updated."}]},"stop":"end_turn"}),
    ] {
        writeln!(log, "{record}").unwrap();
    }
    drop(log);
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            transcript.to_str().unwrap(),
        ],
        &[("EDIT TOTALS READY", "/exit\r")],
        true,
    );
    assert!(result.status.success(), "{}", text(&result).1);
    let status: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("status.json")).unwrap()).unwrap();
    assert_eq!(status["cost"]["total_lines_added"], 3);
    assert_eq!(status["cost"]["total_lines_removed"], 2);
}

#[test]
fn configured_status_line_identifies_a_linked_worktree_and_matches_the_prompt_hook_id() {
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "-qm",
        "initial",
        "--allow-empty",
    ]);
    workspace.git(&["worktree", "add", "-qb", "topic", "linked"]);
    let linked = workspace.path("linked");
    let cwd = linked.join("nested");
    std::fs::create_dir(&cwd).unwrap();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command",
            "command":r#"input=$(cat); if printf '%s' "$input" | grep -q '"prompt_id":'; then
                printf '%s' "$input" > after.json; printf 'STATUS HAS PROMPT ID\n';
            else
                printf '%s' "$input" > before.json; printf 'STATUS AWAITS PROMPT\n';
            fi"#
        },"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":
            r#"cat > submitted.json; printf '%s\n' '{"decision":"block","reason":"Fixture blocks this prompt."}'"#
        }]}]}}).to_string(),
    ).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&cwd)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[
            ("STATUS AWAITS PROMPT", "Test the prompt ID\r"),
            ("STATUS HAS PROMPT ID", "/clear\r"),
            ("STATUS AWAITS PROMPT", "/exit\r"),
        ],
        true,
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    let load = |name| -> Value {
        serde_json::from_slice(&std::fs::read(cwd.join(name)).unwrap()).unwrap()
    };
    let before = load("before.json");
    let after = load("after.json");
    let submitted = load("submitted.json");
    assert_eq!(before["workspace"]["git_worktree"], "linked");
    assert!(before["workspace"].get("repo").is_none());
    assert!(before.get("worktree").is_none());
    assert!(before.get("prompt_id").is_none());
    assert_ne!(before["session_id"], after["session_id"]);
    assert_eq!(after["prompt_id"], submitted["prompt_id"]);
    assert_eq!(after["prompt_id"].as_str().unwrap().len(), 36);
}

#[test]
fn configured_status_line_describes_the_checkout_created_by_worktree_option() {
    let workspace = Workspace::new();
    workspace.init_git();
    workspace.git(&["symbolic-ref", "HEAD", "refs/heads/fixture-main"]);
    workspace.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.test",
        "commit",
        "-qm",
        "initial",
        "--allow-empty",
    ]);
    workspace.git(&[
        "remote",
        "add",
        "origin",
        "build@git.example.test:acme/project.git",
    ]);
    let checkout = workspace.path(".claude/worktrees/demo");
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("settings.json"),
        json!({"disableAgentView":true,"statusLine":{
            "type":"command","command":"cat > status.json; printf 'WORKTREE STATUS READY\\n'"
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        config.join(".claude.json"),
        json!({"projects":{workspace.0.to_str().unwrap():{"hasTrustDialogAccepted":true}}})
            .to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let result = terminal_sequence_with_stdout(
        command,
        &["--worktree", "demo", "--model", "claude-sonnet-5-5"],
        &[("WORKTREE STATUS READY", "/exit\r")],
        true,
    );
    assert!(result.status.success(), "{}", text(&result).1);
    let input: Value =
        serde_json::from_slice(&std::fs::read(checkout.join("status.json")).unwrap()).unwrap();
    assert_eq!(input["workspace"]["project_dir"], json!(workspace.0));
    assert_eq!(input["workspace"]["current_dir"], json!(checkout));
    assert_eq!(input["workspace"]["git_worktree"], "demo");
    assert_eq!(
        input["workspace"]["repo"],
        json!({"host":"git.example.test","owner":"acme","name":"project"})
    );
    assert_eq!(
        input["worktree"],
        json!({
            "name":"demo","path":checkout,"original_cwd":workspace.0,
            "branch":"worktree-demo","original_branch":"fixture-main"
        })
    );
}

#[test]
fn statusline_setup_creates_activates_and_removes_the_personal_script() {
    let workspace = Workspace::new();
    let config = workspace.path("user's config");
    std::fs::create_dir(&config).unwrap();
    let settings = config.join("settings.json");
    std::fs::write(&settings, r#"{"disableAgentView":true,"statusLine":{"type":"command","command":"printf previous","padding":1}}"#).unwrap();
    let proposal =
        json!({"action":"configure","script":"printf 'GENERATED STATUS\\n'"}).to_string();
    let server = FakeAnthropic::answering(&[&proposal]);
    let mut command = noa_code_command(Some(&server), None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("TERM", "xterm");
    let output = clear_statusline_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
            "/statusline Show the current status",
        ],
        &[("Save this status line?", ""), ("Enter reply", "y\r")],
        "\r\n GENERATED STATUS",
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Saved status line script to"), "{screen}");
    let personal: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    assert!(personal.get("statusLine").is_none());
    assert_eq!(personal["disableAgentView"], true);
    let script = std::fs::read_dir(&config)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "sh"))
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&script).unwrap(),
        "printf 'GENERATED STATUS\\n'\n"
    );
    assert!(private(&script));
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert!(
        user_texts(&requests[0])
            .join(" ")
            .contains("Show the current status")
    );
    assert!(requests[0]["tools"].is_null() || requests[0]["tools"] == json!([]));
}

#[test]
fn statusline_clear_is_available_without_a_model_request() {
    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let settings = config.join("settings.json");
    std::fs::write(&settings, r#"{"disableAgentView":true,"statusLine":{"type":"command","command":"printf 'CLEAR ME\\n'"}}"#).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("CLAUDE_CONFIG_DIR", &config)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("TERM", "xterm");
    let output = clear_statusline_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "claude-sonnet-5-5",
        ],
        &[],
        "CLEAR ME",
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Model request failed"), "{screen}");
    let personal: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    assert!(personal.get("statusLine").is_none());
}

fn clear_statusline_terminal(
    command: Command,
    args: &[&str],
    leading_steps: &[(&str, &str)],
    label: &'static str,
) -> Output {
    let mut steps: VecDeque<_> = leading_steps
        .iter()
        .copied()
        .chain([
            (label, "/statusline clear\r"),
            ("Remove the personal status line?", "y\r"),
        ])
        .map(|(prompt, response)| (prompt.to_owned(), response.to_owned()))
        .collect();
    drive_terminal(command, args, true, move |screen| {
        let mut consumed = 0;
        while let Some((prompt, _)) = steps.front() {
            let Some(end) = terminal_prompt(&screen[consumed..], prompt) else {
                return (consumed > 0).then_some((consumed, String::new()));
            };
            consumed += end;
            let (_, response) = steps.pop_front().unwrap();
            if !response.is_empty() {
                return Some((consumed, response));
            }
        }
        let removed = terminal_prompt(screen, "Removed the personal status line.")?;
        let frame = "── Input".as_bytes();
        let start = removed
            + screen[removed..]
                .windows(frame.len())
                .rposition(|bytes| bytes == frame)?;
        let end = start + terminal_prompt(&screen[start..], "Enter send")?;
        terminal_prompt(&screen[start..end], label)
            .is_none()
            .then(|| (end, "/exit\r".into()))
    })
}
