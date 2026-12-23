use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[test]
fn left_arrow_opens_agents_and_escape_returns_to_the_original_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let session_id = "10afcdc3-cd20-4a48-9e7c-8e716186351c";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let output = terminal_sequence_with_stdout(
        command(),
        &["--session-id", session_id, "--name", "foreground fixture"],
        &[
            ("Enter send", "\x1b[D"),
            ("›   ", "\x1b"),
            ("noa-code> ", "/color blue\r"),
            ("Session color set to: blue", "/exit\r"),
            ("New task › ", "\x1b"),
        ],
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    assert!(text(&output).1.contains("foreground fixture"));
    let jobs = command().args(["agents", "--json"]).output().unwrap();
    let list: Value = serde_json::from_slice(&jobs.stdout).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
    assert_eq!(list[0]["sessionId"], session_id);
    let stopped = command().args(["stop", session_id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let path = state.path(&format!("noa-code/sessions/{session_id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.context.color.as_deref(), Some("blue"));

    let disabled = terminal_sequence_with_stdout(
        command(),
        &["--settings", r#"{"leftArrowOpensAgents":false}"#],
        &[("Enter send", "\x1b[D"), ("Enter send", "/exit\r")],
        true,
    );
    assert!(disabled.status.success(), "{}", text(&disabled).1);
    assert!(!text(&disabled).1.contains("Background sessions"));
}

#[test]
fn left_arrow_handoff_preserves_the_current_fast_mode_when_reattached() {
    for (launch_settings, fast_command, confirmation, speed) in [
        (
            r#"{"fastModePerSessionOptIn":true}"#,
            "/fast on\r",
            "Fast mode ON",
            "on",
        ),
        (
            r#"{"fastMode":true}"#,
            "/fast off\r",
            "Fast mode OFF",
            "off",
        ),
    ] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let id = "b3b241b9-dac4-4d05-90eb-28e911d1bf56";
        let command = || {
            let mut command = offline_command(&state, &workspace);
            command
                .env("CLAUDE_CONFIG_DIR", state.path("config"))
                .env_remove("CLAUDE_CODE_DISABLE_FAST_MODE")
                .env("TERM", "xterm");
            command
        };
        let output = terminal_sequence_with_stdout(
            command(),
            &[
                "--session-id",
                id,
                "--model",
                "claude-opus-5-5",
                "--settings",
                launch_settings,
            ],
            &[
                ("Enter send", fast_command),
                (confirmation, ""),
                ("Enter send", "\x1b[D"),
                ("New task › ", "\x1b"),
                ("noa-code> ", "/autocompact\r"),
                ("Auto-compact window", "/exit\r"),
                ("New task › ", "\x1b"),
            ],
            true,
        );
        let stopped = command().args(["stop", id]).output().unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        assert!(stopped.status.success(), "{}", text(&stopped).1);
        let job = state.path(&format!("noa-code/background-sessions/{id}"));
        let run = std::fs::read_to_string(job.join("current")).unwrap();
        let bytes = std::fs::read(job.join(format!("run-{run}/output"))).unwrap();
        let result = serde_json::Deserializer::from_slice(&bytes)
            .into_iter::<Value>()
            .map(Result::unwrap)
            .find(|frame| frame["type"] == "result" && frame["local_command"] == "autocompact")
            .unwrap();
        assert_eq!(result["fast_mode_state"], speed, "{result}");
    }
}

#[test]
fn left_arrow_during_foreground_shell_switches_after_the_result_is_saved() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "94d68143-06cf-457f-b15d-1feabef43dc1";
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--session-id",
            id,
            "--name",
            "shell fixture",
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        &[
            (
                "Enter send",
                "!sleep 1; printf completed-foreground-shell\r",
            ),
            ("Ctrl+C interrupt", "\x1b[D"),
            ("›   ", "\x1b"),
            ("noa-code> ", "\x1a"),
            ("New task › ", "\x1b"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Opening agents after this turn"),
        "{screen}"
    );
    let jobs = command().args(["agents", "--json"]).output().unwrap();
    let list: Value = serde_json::from_slice(&jobs.stdout).unwrap();
    assert_eq!(list[0]["sessionId"], id);
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(saved.messages.len(), 1);
    let blocks = &saved.messages[0].blocks;
    assert_eq!(
        blocks,
        &[
            noa_code_core::Block::Text(
                "<bash-input>sleep 1; printf completed-foreground-shell</bash-input>".into()
            ),
            noa_code_core::Block::Text(
                "<bash-stdout>completed-foreground-shell</bash-stdout><bash-stderr></bash-stderr>"
                    .into()
            ),
        ]
    );
}

#[test]
fn ctrl_b_carries_a_terminal_bash_into_the_background_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "7da48bcb-d625-4275-a5ad-9c266d17c52e";
    let nested = workspace.path("task");
    std::fs::create_dir(&nested).unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--session-id",
            id,
            "--settings",
            r#"{"respondToBashCommands":false}"#,
        ],
        &[
            ("Enter send", "!cd task; printf 'moved-%s\\n' cwd\r"),
            ("moved-cwd", ""),
            (
                "Enter send",
                "!echo $$ >> bash.pid; printf 'live-%s\\n' child; while [ ! -f release ]; do sleep .02; done; printf 'finished-%s\\n' child\r",
            ),
            ("live-child", "\x02"),
            ("Bash running in background as ", ""),
            ("Enter send", "/bg\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(
        output.status.success() && screen.contains("Background session 7da48bcb"),
        "{screen}"
    );
    let pid = std::fs::read_to_string(nested.join("bash.pid")).unwrap();
    let transcript = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    let task = saved
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .find_map(|block| {
            let noa_code_core::Block::Text(text) = block else {
                return None;
            };
            text.strip_prefix("<bash-stdout>Bash running in background as ")?
                .split_once(". Output: ")
                .map(|(id, _)| id)
        })
        .unwrap();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let run = job.join(format!("run-{generation}"));
    let carried: Value =
        serde_json::from_reader(std::fs::File::open(run.join("carried-shells")).unwrap()).unwrap();
    assert_eq!(carried[0]["id"], task);
    assert_eq!(carried[0]["respond"], false);
    let frames = run.join("output");
    std::fs::write(nested.join("release"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let event = loop {
        let log = std::fs::read_to_string(&frames).unwrap();
        if let Some(event) = log
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|frame| frame["subtype"] == "task_notification" && frame["task_id"] == task)
        {
            break event;
        }
        assert!(Instant::now() < deadline, "{log}");
        std::thread::sleep(Duration::from_millis(25));
    };
    assert_eq!(event["status"], "completed");
    let captured = std::fs::read_to_string(event["output_file"].as_str().unwrap()).unwrap();
    assert_eq!(captured, "live-child\nfinished-child\n");
    assert_eq!(
        std::fs::read_to_string(nested.join("bash.pid")).unwrap(),
        pid
    );
    assert!(
        !std::fs::read_to_string(frames)
            .unwrap()
            .contains("Model request failed")
    );
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
}

#[test]
fn foreground_background_handoff_keeps_session_plugin_archives() {
    use zip::{ZipWriter, write::SimpleFileOptions};

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "2473ac78-d98a-4e51-bd10-01320319c943";
    let mut archive = ZipWriter::new(std::fs::File::create(workspace.path("handoff.zip")).unwrap());
    archive
        .start_file(".claude-plugin/plugin.json", SimpleFileOptions::default())
        .unwrap();
    let manifest = json!({"name":"handoff-zip","hooks":{
        "SessionStart":[{"hooks":[{
            "type":"command","command":"rm -f handoff.zip"
        }]}],
        "UserPromptSubmit":[{"hooks":[{
            "type":"command","command":"printf '%s' \"$CLAUDE_PLUGIN_ROOT\" > worker-plugin-root; exit 2"
        }]}],
        "SessionEnd":[{"hooks":[{
            "type":"command",
            "command":"if test -f worker-plugin-root && test \"$(cat worker-plugin-root)\" = \"$CLAUDE_PLUGIN_ROOT\"; then test -d \"$CLAUDE_PLUGIN_ROOT\" && touch worker-plugin-ended; fi"
        }]}],
    }});
    archive.write_all(manifest.to_string().as_bytes()).unwrap();
    archive.finish().unwrap();
    std::fs::create_dir_all(workspace.path("local/.claude-plugin")).unwrap();
    let local = json!({"name":"handoff-dir","hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"touch worker-plugin-dir"
    }]}]}});
    std::fs::write(
        workspace.path("local/.claude-plugin/plugin.json"),
        local.to_string(),
    )
    .unwrap();
    let command = || offline_command(&state, &workspace);
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--session-id",
            id,
            "--plugin-dir",
            "handoff.zip",
            "--plugin-dir",
            "local",
        ],
        &[("Enter send", "/bg Run the plugin fixture.\r")],
        true,
    );
    assert!(
        output.status.success() && text(&output).1.contains("Background session 2473ac78"),
        "{:?}",
        text(&output)
    );
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let run = job.join(format!("run-{generation}"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let observed_result = loop {
        let output = std::fs::read_to_string(run.join("output")).unwrap();
        if output
            .lines()
            .any(|line| line.contains(r#""type":"result""#))
        {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{:?}", text(&stop));
    assert!(observed_result);
    assert!(!workspace.path("handoff.zip").exists());
    assert!(workspace.path("worker-plugin-dir").exists());
    let root =
        PathBuf::from(std::fs::read_to_string(workspace.path("worker-plugin-root")).unwrap());
    assert!(workspace.path("worker-plugin-ended").exists());
    let deadline = Instant::now() + Duration::from_secs(5);
    let carried = run.join("carried-plugins");
    while (root.exists() || carried.exists()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!root.exists(), "temporary plugin remained at {root:?}");
    assert!(!carried.exists(), "staged archive remained at {carried:?}");
}

#[test]
fn foreground_model_handoff_resumes_without_submitting_the_prompt_twice() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "56e628ee-ad79-4628-b120-cd98032e22d0";
    let prompt = "record this prompt exactly once";
    let settings = json!({"fastModePerSessionOptIn":true,"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat >> submitted.json; sleep 1"
    }]}]}});
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", state.path("config"))
            .env_remove("CLAUDE_CODE_DISABLE_FAST_MODE")
            .env("TERM", "xterm");
        command
    };
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "--session-id",
            id,
            "--model",
            "claude-opus-5-5",
            "--settings",
            &settings.to_string(),
            "--name",
            "paused fixture",
            "--",
            prompt,
        ],
        &[
            ("Ctrl+C interrupt", "/fast on\r"),
            ("Fast mode ON", "\x1b[D"),
            ("Opening agents before the next model request", ""),
            ("›   ", "\x1b"),
            ("Model request failed", "/autocompact\r"),
            ("Auto-compact window", "/detach\r"),
            ("New task › ", "\x1b"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Opening agents before the next model request"),
        "{screen}"
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let bytes = std::fs::read(job.join(format!("run-{run}/output"))).unwrap();
    let results = serde_json::Deserializer::from_slice(&bytes)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .filter(|frame| frame["type"] == "result")
        .collect::<Vec<_>>();
    assert_eq!(results[0]["terminal_reason"], "api_error", "{results:?}");
    assert_eq!(results[0]["fast_mode_state"], "off", "{results:?}");
    assert_eq!(results[1]["local_command"], "autocompact", "{results:?}");
    assert_eq!(results[1]["fast_mode_state"], "on", "{results:?}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(
        saved
            .messages
            .iter()
            .filter(|message| message.has_user_input())
            .count(),
        1
    );
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .any(|line| { serde_json::from_str::<Value>(line).unwrap()["turn_paused"] == true })
    );
    let hook: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("submitted.json")).unwrap()).unwrap();
    assert_eq!(hook["prompt"], prompt);
}
