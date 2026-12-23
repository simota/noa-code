use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::terminal::run_on_terminal;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::Value;
use std::path::PathBuf;

#[test]
fn interactive_usage_retries_an_unavailable_gateway_without_leaving_the_report() {
    retry_unavailable_usage_gateway(true);
}

#[test]
fn fullscreen_usage_retries_an_unavailable_gateway_without_leaving_the_report() {
    retry_unavailable_usage_gateway(false);
}

fn retry_unavailable_usage_gateway(plain: bool) {
    let workspace = Workspace::new();
    let path = workspace.path("usage.jsonl");
    let journal = noa_code_agent::Session::create(
        &path,
        noa_code_agent::SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Usage fixture".into(),
            agent: None,
        },
    )
    .unwrap();
    drop(journal);
    let before = std::fs::read(&path).unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("ANTHROPIC_AUTH_TOKEN", "usage-fixture")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:0")
        .env("NO_PROXY", "127.0.0.1")
        .env("XDG_STATE_HOME", &workspace.0);
    let mut args = vec!["--resume", path.to_str().unwrap(), "/usage"];
    let steps = if plain {
        args.insert(0, "--plain");
        [
            ("Usage options: ", "r\n"),
            ("Usage options: ", "\n"),
            ("noa-code> ", "/exit\n"),
        ]
    } else {
        [
            ("r Retry", "r"),
            ("r Retry", "\x1b"),
            ("Enter send", "/exit\r"),
        ]
    };
    let output = terminal_sequence_with_stdout(command, &args, &steps, true);
    let (_, terminal) = text(&output);
    assert!(output.status.success(), "{terminal}");
    assert_eq!(
        terminal
            .matches("Account usage is temporarily unavailable.")
            .count(),
        2,
        "{terminal}"
    );
    assert_eq!(terminal.matches("r Retry").count(), 2, "{terminal}");
    assert!(terminal.contains("Estimated cost:"), "{terminal}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn interactive_usage_switches_periods_and_applies_effort_with_the_fix_key() {
    use noa_code_agent::{
        RecordedUsage, RequestActivity, RequestExtensions, ScheduledRun, Session, SessionConfig,
    };
    use noa_code_core::TokenUsage;
    use std::time::{SystemTime, UNIX_EPOCH};

    let workspace = Workspace::new();
    let path = workspace.path("usage.jsonl");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut journal = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "xhigh".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    for (id, age, input, effort, server, skill, agent) in [
        (1, 60, 100, "high", "wiki", "toolbox:lint", None),
        (
            2,
            2 * 86_400,
            300,
            "xhigh",
            "storage",
            "toolbox:review",
            Some("toolbox:auditor"),
        ),
    ] {
        journal
            .start_scheduled_run(ScheduledRun {
                id: format!("run-{id}").into(),
                prompt: "Review CI".into(),
                cadence: if id == 1 {
                    "Self-paced"
                } else {
                    "Cron 0 * * * *"
                }
                .into(),
                unix_seconds: now - age,
            })
            .unwrap();
        journal
            .record_request_usage(RecordedUsage {
                tokens: TokenUsage {
                    input_tokens: Some(input),
                    ..TokenUsage::default()
                },
                activity: Some(RequestActivity {
                    id: format!("{id:032x}"),
                    unix_seconds: now - age,
                    mcp_servers: Some([server.to_owned()].into()),
                    cache_inputs: None,
                    extensions: Some(Box::new(RequestExtensions {
                        skills: [skill.to_owned()].into(),
                        subagent: agent.map(str::to_owned),
                        plugins: ["toolbox".into()].into(),
                        scheduled_run: Some(format!("run-{id}")),
                    })),
                }),
                effort: Some(effort.into()),
                ..RecordedUsage::default()
            })
            .unwrap();
    }
    drop(journal);

    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--plain", "--resume", path.to_str().unwrap(), "/usage"],
        &[
            ("Usage options: ", "d\n"),
            ("Usage options: ", "f\n"),
            ("Usage options: ", "w\n"),
            ("Usage options: ", "f\n"),
            ("noa-code> ", "/exit\n"),
        ],
        true,
    );
    let (_, terminal) = text(&output);
    assert!(output.status.success(), "{terminal}");
    assert!(terminal.contains("Last 24 hours"), "{terminal}");
    assert_eq!(
        terminal.matches("1 model request · 100 tokens").count(),
        2,
        "{terminal}"
    );
    assert!(terminal.contains("Last 7 days"), "{terminal}");
    assert!(
        terminal.contains("2 model requests · 400 tokens"),
        "{terminal}"
    );
    assert!(terminal.contains("f Fix 1 of 1"), "{terminal}");
    assert_eq!(
        terminal
            .matches("wiki · 100% · 1 request · 100 tokens")
            .count(),
        2,
        "{terminal}"
    );
    assert_eq!(
        terminal
            .matches("storage · 75% · 1 request · 300 tokens")
            .count(),
        2,
        "{terminal}"
    );
    assert_eq!(
        terminal
            .matches("wiki · 25% · 1 request · 100 tokens")
            .count(),
        2,
        "{terminal}"
    );
    assert_eq!(Session::read(&path).unwrap().config.effort, "high");
    assert_eq!(
        terminal.matches("Review CI · Self-paced").count(),
        4,
        "{terminal}"
    );
    assert!(
        terminal.contains("1 run · 100 tokens · 100/run"),
        "{terminal}"
    );
    assert!(
        terminal.contains("2 runs · 400 tokens · 200/run"),
        "{terminal}"
    );
    for row in [
        "toolbox:lint · 100% · 1 request · 100 tokens",
        "toolbox:review · 75% · 1 request · 300 tokens",
        "toolbox:auditor · 75% · 1 request · 300 tokens",
        "toolbox · 100% · 2 requests · 400 tokens",
    ] {
        assert_eq!(terminal.matches(row).count(), 2, "{terminal}");
    }
}

#[test]
fn doctor_reports_weekly_usage_and_applies_confirmed_effort_from_the_terminal() {
    use noa_code_agent::{RecordedUsage, RequestActivity, Session, SessionConfig};
    use noa_code_core::TokenUsage;
    use std::time::{SystemTime, UNIX_EPOCH};

    let workspace = Workspace::new();
    let config = workspace.path("config");
    std::fs::create_dir(&config).unwrap();
    let session = |id: u64| {
        let path = workspace.path(&format!(
            "noa-code/sessions/00000000-0000-4000-8000-{id:012x}/interactive.jsonl"
        ));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let usage = |id: u64, unix_seconds, input_tokens, effort: &str, fast| RecordedUsage {
        model: Some("claude-sonnet-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(input_tokens),
            fast,
            ..TokenUsage::default()
        },
        activity: Some(RequestActivity {
            id: format!("{id:032x}"),
            unix_seconds,
            mcp_servers: None,
            cache_inputs: None,
            extensions: None,
        }),
        effort: Some(effort.to_owned()),
        ..RecordedUsage::default()
    };
    let path = session(1);
    let mut journal = Session::create(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "xhigh".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: String::new(),
            agent: None,
        },
    )
    .unwrap()
    .into_journal();
    for entry in [
        usage(1, now, 400, "xhigh", false),
        usage(2, now - 60, 200, "high", true),
        usage(3, now - 120, 400, "high", false),
        usage(4, now - 7 * 86_400 - 60, 1000, "max", true),
    ] {
        journal.record_request_usage(entry).unwrap();
    }
    journal.branch(&session(2), "Copy").unwrap();
    drop(journal);
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &config)
            .env("CLAUDE_CONFIG_DIR", &config)
            .env("XDG_STATE_HOME", &workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("TERM", "dumb")
            .current_dir(&workspace.0);
        command
    };
    let before = std::fs::read(&path).unwrap();
    let output = command()
        .args([
            "-p",
            "--resume",
            path.to_str().unwrap(),
            "--output-format",
            "json",
            "/doctor",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", text(&output));
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let report = value["result"].as_str().unwrap();
    for detail in [
        "3 model requests · 1000 tokens",
        "40% of recorded tokens · 1 request · Use high effort",
        "20% of recorded tokens · 1 request · Turn off fast mode",
    ] {
        assert!(report.contains(detail), "{report}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
    for (answer, effort) in [("no\n", "xhigh"), ("yes\n", "high")] {
        let output = terminal_sequence(
            command(),
            &[
                "--plain",
                "--resume",
                path.to_str().unwrap(),
                "--settings",
                r#"{"permissions":{"disableAutoMode":"disable"}}"#,
                "/doctor",
            ],
            &[("Type yes to approve: ", answer), ("noa-code> ", "/exit\n")],
        );
        assert!(output.status.success(), "{:?}", text(&output));
        assert!(
            text(&output)
                .1
                .contains(r#"Allow usage recommendation "/effort high"?"#),
            "{:?}",
            text(&output),
        );
        assert_eq!(Session::read(&path).unwrap().config.effort, effort);
    }
}

#[test]
fn interactive_stats_counts_recorded_activity_across_workspaces_and_deduplicates_branches() {
    use noa_code_agent::{RecordedUsage, RequestActivity, Session, SessionConfig};
    use noa_code_core::TokenUsage;
    use std::time::{SystemTime, UNIX_EPOCH};

    let workspace = Workspace::new();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let make_path = |id: u64| {
        let path = workspace.path(&format!(
            "noa-code/sessions/00000000-0000-4000-8000-{id:012x}/interactive.jsonl"
        ));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    };
    let origin = workspace.path("origin");
    let second = workspace.path("other");
    std::fs::create_dir(&origin).unwrap();
    std::fs::create_dir(&second).unwrap();
    let config = |cwd: PathBuf| SessionConfig {
        cwd,
        provider: "anthropic".into(),
        model: "claude-sonnet-5-5".into(),
        effort: "high".into(),
        permissions: "workspace-write".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let record = |id: u64, timestamp, input| RecordedUsage {
        model: Some("claude-sonnet-5-5".into()),
        tokens: TokenUsage {
            input_tokens: Some(input),
            ..TokenUsage::default()
        },
        activity: Some(RequestActivity {
            id: format!("{id:032x}"),
            unix_seconds: timestamp,
            mcp_servers: None,
            cache_inputs: None,
            extensions: None,
        }),
        ..RecordedUsage::default()
    };
    let active = make_path(1);
    let mut journal = Session::create(&active, config(origin.clone()))
        .unwrap()
        .into_journal();
    journal.record_request_usage(record(1, stamp, 100)).unwrap();
    journal.branch(&make_path(2), "Copy").unwrap();
    drop(journal);
    let mut other = Session::create(&make_path(3), config(second.clone()))
        .unwrap()
        .into_journal();
    other
        .record_request_usage(record(2, stamp.saturating_sub(86_400), 50))
        .unwrap();
    drop(other);
    let mut older = Session::create(&make_path(4), config(second))
        .unwrap()
        .into_journal();
    older
        .record_request_usage(RecordedUsage {
            tokens: TokenUsage {
                input_tokens: Some(70),
                ..TokenUsage::default()
            },
            ..RecordedUsage::default()
        })
        .unwrap();
    drop(older);
    std::fs::write(make_path(5), "Unreadable transcript.").unwrap();

    let mut command = noa_code_command(None, None);
    command
        .current_dir(&origin)
        .env("ANTHROPIC_API_KEY", "test-key")
        .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
        .env("XDG_STATE_HOME", &workspace.0);
    let before = std::fs::read(&active).unwrap();
    let output = run_on_terminal(
        command,
        &["repl", "--plain", "--resume", active.to_str().unwrap()],
        "/stats\n/exit\n",
    );
    assert!(output.status.success(), "{:?}", text(&output));
    let (stdout, _) = text(&output);
    assert!(
        stdout.contains("Sessions: 3   Model replies: 2"),
        "{stdout}"
    );
    assert!(stdout.contains("Total tokens: 150"), "{stdout}");
    assert!(
        stdout.contains("Sessions with undated replies: 1"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Skipped unreadable sessions: 1"),
        "{stdout}"
    );
    assert_eq!(std::fs::read(active).unwrap(), before);
}
