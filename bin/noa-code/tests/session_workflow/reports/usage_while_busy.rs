use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;

#[test]
fn interactive_usage_and_aliases_report_during_a_running_turn() {
    use noa_code_agent::{RecordedUsage, RequestActivity, Session, SessionConfig};
    use noa_code_core::{StopReason, TokenUsage};

    let workspace = Workspace::new();
    let state = Workspace::new();
    let path = workspace.path("usage.jsonl");
    let mut journal = Session::save(
        &path,
        SessionConfig {
            cwd: workspace.0.clone(),
            provider: "anthropic".into(),
            model: "claude-sonnet-5-5".into(),
            effort: "medium".into(),
            permissions: "workspace-write".into(),
            compaction: false,
            system: "Usage fixture".into(),
            agent: None,
        },
        &[],
        Some(&StopReason::EndTurn),
    )
    .unwrap()
    .into_journal();
    journal
        .record_request_usage(RecordedUsage {
            model: Some("claude-sonnet-5-5".into()),
            tokens: TokenUsage {
                input_tokens: Some(1000),
                output_tokens: Some(200),
                ..Default::default()
            },
            activity: Some(RequestActivity {
                id: "00000000000000000000000000000021".into(),
                unix_seconds: 1_700_000_000,
                mcp_servers: None,
                cache_inputs: None,
                extensions: None,
            }),
            ..Default::default()
        })
        .unwrap();
    drop(journal);
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--resume",
            path.to_str().unwrap(),
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Hold this turn",
        ],
        true,
        move |screen| {
            let (end, input) = match step {
                0 => (terminal_prompt(screen, "Working · /btw")?, "/usage\r"),
                1 => (terminal_prompt(screen, "Model replies: 1")?, "/cost\r"),
                2 => (terminal_prompt(screen, "Estimated cost:")?, "/stats\r"),
                3 => {
                    let end = terminal_prompt(screen, "Model replies: 1")?;
                    std::fs::write(&release, "").unwrap();
                    (end, "")
                }
                4 => {
                    let hook = terminal_prompt(screen, "The worker completed its hook.")?;
                    let end = terminal_prompt(&screen[hook..], "Enter send")?;
                    (hook + end, "/exit\r")
                }
                _ => return None,
            };
            step += 1;
            Some((end, input.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let working = &screen[..screen.find("The worker completed its hook.").unwrap()];
    assert_eq!(working.matches("Estimated cost:").count(), 2, "{working}");
    assert_eq!(working.matches("Model replies: 1").count(), 2, "{working}");
    assert!(!working.contains("Queued: /"), "{working}");
}

#[test]
fn interactive_status_is_displayed_before_the_turn_finishes() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut step = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "Hold this turn",
        ],
        true,
        move |screen| {
            let (end, input) = match step {
                0 => (terminal_prompt(screen, "Working · /btw")?, "/status\r"),
                1 => {
                    let heading = terminal_prompt(screen, "Session status")?;
                    let end = terminal_prompt(&screen[heading..], "Saving")?;
                    std::fs::write(&release, "").unwrap();
                    (heading + end, "")
                }
                2 => {
                    let hook = terminal_prompt(screen, "The worker completed its hook.")?;
                    let end = terminal_prompt(&screen[hook..], "Enter send")?;
                    (hook + end, "/exit\r")
                }
                _ => return None,
            };
            step += 1;
            Some((end, input.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let status = screen.find("Session status").unwrap();
    let resumed = screen.find("The worker completed its hook.").unwrap();
    assert!(status < resumed, "{screen}");
    let report = &screen[status..resumed];
    assert!(
        report.contains("Version") && report.contains("Session kind"),
        "{report}"
    );
    assert!(
        report.contains("interactive") && report.contains("sonnet"),
        "{report}"
    );
    assert!(report.contains("Peer address"), "{report}");
    assert!(!screen.contains("Queued: /status"), "{screen}");
}
