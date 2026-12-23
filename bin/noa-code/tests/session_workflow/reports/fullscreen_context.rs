use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use std::collections::VecDeque;

#[test]
fn fullscreen_reports_show_status_and_cost_from_the_idle_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions"],
        &[
            ("Enter send", "/status\r"),
            ("Esc closes", "\x1b"),
            ("Enter send", "/cost\r"),
            ("Esc closes", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Session status"));
    assert!(screen.contains("Session kind"));
    assert!(screen.contains("Peer address"), "{screen}");
    assert!(screen.contains("Not connected"), "{screen}");
    assert!(screen.contains("Session cost"));
    assert!(screen.contains("Estimated cost:"));
}

#[test]
fn fullscreen_context_collapses_items_until_all_is_requested() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        workspace.path("CLAUDE.md"),
        "Context fixture instruction.\n",
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env_remove("NO_COLOR")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--trust-project-instructions", "--model", "sonnet"],
        &[
            ("Enter send", "/context\r"),
            ("Esc closes", "\x1b"),
            ("Enter send", "/context all\r"),
            ("Esc closes", "\x1b[F"),
            ("CLAUDE.md", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let collapsed = &screen[screen.find("Context usage ·").unwrap()..];
    let (collapsed, expanded) =
        collapsed.split_at(collapsed[1..].find("Context usage ·").unwrap() + 1);
    assert!(collapsed.contains("tokens used"), "{collapsed}");
    assert!(
        collapsed.contains("▉") && collapsed.contains("·"),
        "{collapsed}"
    );
    assert!(
        collapsed
            .lines()
            .any(|line| line.starts_with("\x1b[38;5;") && line.contains("m▉\x1b[0m")),
        "{collapsed}"
    );
    assert!(collapsed.contains("/context all"), "{collapsed}");
    assert!(!collapsed.contains("CLAUDE.md"), "{collapsed}");
    assert!(
        expanded.contains("Instruction files:")
            && expanded
                .lines()
                .any(|line| line.contains("CLAUDE.md · ") && line.contains("estimated tokens")),
        "{expanded}"
    );
}

#[test]
fn fullscreen_context_closes_and_returns_to_unrouted_startup() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env_remove("ANTHROPIC_API_KEY")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &["--auto-route", "--trust-project-instructions", "/context"],
        &[
            ("Esc closes", "\x1b"),
            ("Enter send", "/context all\r"),
            ("Esc closes", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let report = screen.find("Context usage ·").unwrap();
    let hint = screen[report..].find("Esc closes").unwrap() + report;
    assert!(
        screen[report..hint].contains("Capacity is provisional until a model is selected"),
        "{screen}"
    );
    assert!(screen[hint..].contains("Enter send"), "{screen}");
    assert!(screen[hint..].contains("Context usage ·"), "{screen}");
}

#[test]
fn fullscreen_context_shows_the_amount_over_the_model_window() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        workspace.path("CLAUDE.md"),
        "Context fixture instruction.\n".repeat(250),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "1000")
        .env("DISABLE_COMPACT", "1")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "/context",
        ],
        &[("Esc closes", "\x1b"), ("Enter send", "/exit\r")],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let report = &screen[screen.find("Context usage ·").unwrap()..];
    let tokens = report
        .lines()
        .nth(1)
        .unwrap()
        .split_once(" / 1000 tokens used")
        .unwrap()
        .0
        .parse::<u64>()
        .unwrap();
    assert!(tokens > 1000, "{report}");
    assert!(
        report.contains(&format!(
            "Over the context window by {} tokens. Use /compact",
            tokens - 1000
        )),
        "{report}"
    );
    assert!(
        report.contains("Review large instruction files with /memory."),
        "{report}"
    );
}

#[test]
fn fullscreen_context_during_work_expands_items_and_keeps_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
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
        r#"{"bindings":[{"context":"Chat","bindings":{"ctrl+g":"command:context"}}]}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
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
            "Hold for foreground context",
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Working · /btw")?, "/context all\r"),
                1 => (terminal_prompt(screen, "Esc closes")?, "\x1b[F"),
                2 => (terminal_prompt(screen, "CLAUDE.md · ")?, "\x1b"),
                3 => (
                    terminal_prompt(screen, "Working · /btw")?,
                    "draft survives\x07",
                ),
                4 => {
                    let end = terminal_prompt(screen, "Esc closes")?;
                    assert!(!finished.exists());
                    std::fs::write(&release, "").unwrap();
                    (end, "")
                }
                5 => {
                    if !finished.exists() {
                        return None;
                    }
                    (terminal_prompt(screen, "Esc closes")?, "\x1b")
                }
                6 => {
                    let end = terminal_prompt(screen, "The worker completed its hook.")?;
                    (
                        end + terminal_prompt(&screen[end..], "› draft survives")?,
                        "\x03/exit\r",
                    )
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, reports) = screen.split_once("Context usage ·").unwrap();
    let first_close = reports.find("Esc closes").unwrap();
    let after_expanded = reports[first_close..]
        .split_once("draft survives")
        .unwrap()
        .1;
    let (_, collapsed) = after_expanded.split_once("Context usage ·").unwrap();
    let (collapsed, _) = collapsed
        .split_once("The worker completed its hook.")
        .unwrap();
    assert!(reports.contains("CLAUDE.md · "), "{reports}");
    assert!(
        collapsed.contains("tokens used") && collapsed.contains("Use /context all"),
        "{collapsed}"
    );
    assert!(!collapsed.contains("CLAUDE.md"), "{collapsed}");
    assert!(!screen.contains("Queued: /context"), "{screen}");
    assert!(!screen.contains("You  draft survives"), "{screen}");
}

#[test]
fn classic_context_during_work_reports_before_the_active_turn_finishes() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1")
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
            "Hold for foreground context",
        ],
        true,
        move |screen| {
            let (end, keys) = match step {
                0 => (terminal_prompt(screen, "Working · /btw")?, "/context\r"),
                1 => {
                    let end = terminal_prompt(screen, "Model: claude-sonnet")?;
                    assert!(!finished.exists());
                    std::fs::write(&release, "").unwrap();
                    (end, "")
                }
                2 => {
                    let end = terminal_prompt(screen, "The worker completed its hook.")?;
                    (
                        end + terminal_prompt(&screen[end..], "Enter send")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            step += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (_, report) = screen.split_once("Context usage").unwrap();
    let (report, _) = report.split_once("The worker completed its hook.").unwrap();
    assert!(report.contains("Token usage is estimated"), "{report}");
    assert!(!screen.contains("Queued: /context"), "{screen}");
}

#[test]
fn fullscreen_reports_keep_the_draft_and_work_running_while_they_are_open() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Chat","bindings":{
            "ctrl+g":"command:status","ctrl+u":"command:usage",
            "ctrl+p":"command:cost","ctrl+r":"command:stats"
        }}]}"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_NO_FLICKER", "1")
        .env_remove("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN")
        .env("TERM", "xterm")
        .current_dir(&workspace.0);
    let mut steps = VecDeque::from([
        ("Working · /btw", "draft awaiting review\x07"),
        ("Session status", "\x1b"),
        ("› draft awaiting review", "\x15"),
        ("Session usage", "\x1b"),
        ("› draft awaiting review", "\x10"),
        ("Session cost", "\x1b"),
        ("› draft awaiting review", "\x12"),
        ("Local activity · All time", ""),
        ("Esc closes", "\x1b"),
        ("The worker completed its hook.", ""),
        ("› draft awaiting review", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "Hold this turn",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            if marker == "Esc closes" && !finished.is_file() {
                return None;
            }
            let end = terminal_prompt(screen, marker)?;
            let end = match marker {
                "Session status"
                | "Session usage"
                | "Session cost"
                | "Local activity · All time" => {
                    end + terminal_prompt(&screen[end..], "Esc closes")?
                }
                _ => end,
            };
            if marker == "Local activity · All time" {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Queued: /"), "{screen}");
    assert!(!screen.contains("You  draft awaiting review"), "{screen}");
}
