use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[test]
fn agents_view_reports_session_usage_while_the_worker_is_busy() {
    background_reports_during_a_running_turn(true);
}

#[test]
fn attached_terminal_reports_status_and_usage_while_the_worker_is_busy() {
    background_reports_during_a_running_turn(false);
}

#[test]
fn attached_terminal_context_keeps_the_draft_and_the_running_worker() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2040";
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    std::fs::write(
        workspace.path("CLAUDE.md"),
        "Context fixture instruction.\n",
    )
    .unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{"meta+g":"command:context"}}]}"#,
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .current_dir(&workspace.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Hold for attached context",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let mut step = 0;
    let expand = format!("{}/context all\r", "\x7f".repeat("draft survives".len()));
    let output = drive_terminal(command(), &["attach", id], false, move |screen| {
        let (end, keys) = match step {
            0 => (
                terminal_prompt(screen, "noa-code> ")?,
                "draft survives\x1bg",
            ),
            1 => {
                let end = terminal_prompt(screen, "Esc closes")?;
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
                let deadline = Instant::now() + Duration::from_secs(3);
                while !finished.exists() {
                    assert!(
                        Instant::now() < deadline,
                        "worker did not finish with context open"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                (end, "\x1b")
            }
            2 => {
                let end = terminal_prompt(screen, "The worker completed its hook.")?;
                (
                    end + terminal_prompt(&screen[end..], "draft survives")?,
                    expand.as_str(),
                )
            }
            3 => (terminal_prompt(screen, "Esc closes")?, "\x1b[F"),
            4 => (terminal_prompt(screen, "CLAUDE.md · ")?, "\x1b"),
            5 => (terminal_prompt(screen, "noa-code> ")?, "/detach\r"),
            _ => return None,
        };
        step += 1;
        Some((end, keys.into()))
    });
    assert!(
        command()
            .args(["stop", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let report = &screen[screen.find("Context usage ·").unwrap()..];
    let (collapsed, remaining) = report.split_once("The worker completed its hook.").unwrap();
    assert!(
        collapsed.contains("tokens used") && collapsed.contains("Use /context all"),
        "{collapsed}"
    );
    assert!(!collapsed.contains("CLAUDE.md"), "{collapsed}");
    assert!(
        remaining.contains("Instruction files:") && remaining.contains("CLAUDE.md · "),
        "{remaining}"
    );
    assert!(
        !screen.contains("Message queued.") && !screen.contains("Interrupt requested."),
        "{screen}"
    );
}

fn background_reports_during_a_running_turn(peek: bool) {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2039";
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let mut journal = noa_code_agent::Session::save(
        &transcript,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Test fixture".into(),
            agent: None,
        },
        &[],
        Some(&noa_code_core::StopReason::EndTurn),
    )
    .unwrap()
    .into_journal();
    journal
        .record_request_usage(noa_code_agent::RecordedUsage {
            model: Some("claude-sonnet-5-5".into()),
            tokens: noa_code_core::TokenUsage {
                input_tokens: Some(1000),
                output_tokens: Some(200),
                inference_geo: Some(noa_code_core::InferenceGeo::Us),
                ..Default::default()
            },
            api_duration_ms: Some(420),
            activity: Some(noa_code_agent::RequestActivity {
                id: "00000000000000000000000000000022".into(),
                unix_seconds: 1_700_000_000,
                mcp_servers: None,
                cache_inputs: None,
                extensions: None,
            }),
            effort: None,
        })
        .unwrap();
    drop(journal);
    std::fs::write(
        workspace.path("hold-hook.sh"),
        r#"cat >/dev/null
touch hook-started
tries=0
while [ ! -f release ] && [ "$tries" -lt 250 ]; do
    sleep .02
    tries=$((tries + 1))
done
touch hook-finished
printf '%s\n' '{"decision":"block","reason":"Usage fixture turn finished."}'
"#,
    )
    .unwrap();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./hold-hook.sh"
    }]}]}})
    .to_string();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command.env("TERM", "xterm");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--resume",
            id,
            "--name",
            "Hold usage",
            "--trust-project-instructions",
            "--settings",
            &settings,
            "held prompt",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !workspace.path("hook-started").exists() {
        assert!(Instant::now() < deadline, "prompt hook did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let release = workspace.path("release");
    let finished = workspace.path("hook-finished");
    let mut steps = VecDeque::new();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let output = job.join(format!("run-{run}/output"));
    if peek {
        steps.push_back(("Hold usage  ·  ", "\x1b[B "));
        steps.push_back(("Reply › ", "/status\r"));
        steps.push_back(("Session kind  background job · unattended", "/usage\r"));
    } else {
        steps.push_back(("noa-code> ", "/status\r"));
        steps.push_back(("Session kind  background job · attached", "/usage\r"));
    }
    steps.push_back(("Usage:                 1000 input, 200 output", "/cost\r"));
    steps.push_back(("Estimated cost:        $0.0044", "/stats\r"));
    steps.push_back(("Local activity · All time (UTC)", ""));
    if peek {
        steps.push_back(("Usage fixture turn finished.", "\x1b"));
        steps.push_back(("New task › ", "\x1b"));
    } else {
        steps.push_back(("Usage fixture turn finished.", "/stats\r"));
        steps.push_back(("Model replies: 1", "\x1a"));
    }
    let args: &[&str] = if peek { &["agents"] } else { &["attach", id] };
    let mut reports_seen = 0;
    let attached = drive_terminal(command(), args, false, move |screen| {
        let (marker, keys) = steps.front().copied()?;
        let end = terminal_prompt(screen, marker)?;
        if marker.starts_with("Usage:")
            || marker.starts_with("Estimated cost:")
            || marker.starts_with("Local activity")
            || marker == "Model replies: 1"
        {
            let reports = std::fs::read_to_string(&output)
                .unwrap()
                .matches(r#""subtype":"background_usage_report""#)
                .count();
            if reports <= reports_seen {
                return None;
            }
            reports_seen += 1;
        }
        steps.pop_front();
        if marker.starts_with("Local activity") {
            assert!(!finished.exists());
            std::fs::write(&release, "").unwrap();
        }
        Some((end, keys.into()))
    });
    let stopped = command().args(["stop", id]).output().unwrap();
    let screen = text(&attached).1;
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert!(attached.status.success(), "{screen}");
    assert!(screen.contains("Version  "), "{screen}");
    assert!(screen.contains("Peer address"), "{screen}");
    assert!(
        screen.contains("Estimated cost:        $0.0044"),
        "{screen}"
    );
    let logs = command().args(["logs", id]).output().unwrap();
    let (reports, errors) = text(&logs);
    assert!(logs.status.success(), "{errors}");
    let (working, idle) = reports.split_once("Usage fixture turn finished.").unwrap();
    assert_eq!(working.matches("Estimated cost:").count(), 2, "{working}");
    assert_eq!(working.matches("Model replies: 1").count(), 2, "{working}");
    assert_eq!(
        idle.matches("Model replies: 1").count(),
        usize::from(!peek),
        "{idle}"
    );
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.context.recorded_usage.len(), 1);
    assert!(!saved.messages.iter().any(|message| {
        let text = noa_code_agent::response_text(&message.blocks);
        ["/status", "/usage", "/cost", "/stats"]
            .iter()
            .any(|command| text.contains(command))
    }));
}

#[test]
fn attached_model_picker_keeps_a_session_only_choice_across_respawn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "ced9f334-ea0a-426c-b2f2-bd745143fa38";
    let settings = r#"{"model":"sonnet"}"#;
    std::fs::write(state.path("settings.json"), settings).unwrap();
    let hooks = hook_completing_during_edit(&workspace);
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    let launch = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "first prompt",
        ])
        .output()
        .unwrap();
    assert!(launch.status.success(), "{}", text(&launch).1);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut steps = VecDeque::from([
        ("noa-code> ", "/model\r"),
        ("> ● sonnet", "\x1b[B\x1b[Cs"),
        ("Set model to `haiku` for this session only", ""),
        ("The worker completed its hook.", "\x1a"),
    ]);
    let attached = drive_terminal(command(), &["attach", id], false, move |screen| {
        let (marker, keys) = steps.front().copied()?;
        let end = terminal_prompt(screen, marker)?;
        steps.pop_front();
        if marker.starts_with("Set model") {
            assert!(!finished.exists());
            std::fs::write(&release, "").unwrap();
        }
        Some((end, keys.into()))
    });
    assert!(attached.status.success(), "{}", text(&attached).1);
    assert_eq!(
        std::fs::read_to_string(state.path("settings.json")).unwrap(),
        settings
    );
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    let saved = noa_code_agent::Session::read(&transcript).unwrap();
    assert_eq!(saved.config.model, "haiku");
    assert_eq!(saved.config.effort, "high");
    let restarted = command()
        .args(["respawn", id, "--trust-project-instructions"])
        .output()
        .unwrap();
    assert!(restarted.status.success(), "{}", text(&restarted).1);
    let attached = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "/model\r"),
            ("> ● haiku  ", ""),
            ("  high  ", "\x1b[A\r"),
            ("Set model to `claude-sonnet-5-5`", "\x1a"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(attached.status.success(), "{}", text(&attached).1);
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let configured: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(configured["model"], "claude-sonnet-5-5");
    assert_eq!(
        noa_code_agent::Session::read(&transcript)
            .unwrap()
            .config
            .model,
        "claude-sonnet-5-5"
    );
}
