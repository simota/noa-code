use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn goal_status_is_available_during_manual_compaction() {
    use noa_code_agent::{Session, SessionConfig};
    use noa_code_core::{Block, Message, Role, StopReason};

    for attached in [false, true] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let id = "1a5de2cd-fbae-4e12-86cc-fbcf94fd8250";
        let path = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut journal = Session::save(
            &path,
            SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "workspace-write".into(),
                compaction: true,
                system: "Compaction fixture".into(),
                agent: None,
            },
            &[
                Message {
                    role: Role::User,
                    blocks: vec![Block::Text("Keep this question.".into())],
                },
                Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text("Keep this answer.".into())],
                },
            ],
            Some(&StopReason::EndTurn),
        )
        .unwrap()
        .into_journal();
        journal
            .set_goal(Some("Keep evaluating the fixture"))
            .unwrap();
        drop(journal);
        std::fs::write(
            workspace.path("hold-compact.sh"),
            r#"cat >/dev/null
touch compact-started
tries=0
while [ ! -f compact-release ] && [ "$tries" -lt 250 ]; do
    sleep .02
    tries=$((tries + 1))
done
printf '%s\n' 'Fixture stopped compaction.' >&2
exit 2
"#,
        )
        .unwrap();
        let settings = json!({"hooks":{"PreCompact":[{"matcher":"manual","hooks":[{
            "type":"command","command":"sh ./hold-compact.sh"
        }]}]}})
        .to_string();
        let command = || {
            let mut command = noa_code_command(None, None);
            command
                .current_dir(&workspace.0)
                .env("XDG_STATE_HOME", &state.0)
                .env("CLAUDE_CONFIG_DIR", &state.0)
                .env("ANTHROPIC_API_KEY", "fixture")
                .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                .env("TERM", "xterm");
            command
        };
        let compact = [
            "--resume",
            id,
            "--trust-project-instructions",
            "--settings",
            &settings,
            "/compact",
        ];
        let attach = ["attach", id];
        if attached {
            let launched = command().arg("--bg").args(compact).output().unwrap();
            assert!(launched.status.success(), "{}", text(&launched).1);
        }

        let started = workspace.path("compact-started");
        let release = workspace.path("compact-release");
        let mut step = 0;
        let result = drive_terminal(
            command(),
            if attached { &attach } else { &compact[..] },
            !attached,
            move |screen| {
                let (end, input) = match step {
                    0 if started.is_file() => {
                        (terminal_prompt(screen, "Goal active ·")?, "/goal\r")
                    }
                    1 => {
                        let end = terminal_prompt(screen, "Tokens: 0")?;
                        std::fs::write(&release, "").unwrap();
                        (end, "")
                    }
                    2 => {
                        let stopped = terminal_prompt(screen, "Fixture stopped compaction.")?;
                        let (prompt, input) = if attached {
                            ("noa-code> ", "\x1a")
                        } else {
                            ("Enter send", "/exit\r")
                        };
                        (
                            stopped + terminal_prompt(&screen[stopped..], prompt)?,
                            input,
                        )
                    }
                    _ => return None,
                };
                step += 1;
                Some((end, input.into()))
            },
        );
        if attached {
            let stopped = command().args(["stop", id]).output().unwrap();
            assert!(stopped.status.success(), "{}", text(&stopped).1);
        }
        let (_, screen) = text(&result);
        assert!(result.status.success(), "{screen}");
        assert!(
            screen.find("Tokens: 0").unwrap() < screen.find("Fixture stopped compaction.").unwrap(),
            "{screen}",
        );
        let saved = Session::read(&path).unwrap();
        assert_eq!(
            saved.context.goal.as_deref(),
            Some("Keep evaluating the fixture")
        );
        assert!(saved.context.compaction.is_none());
    }
}

#[test]
fn terminal_goal_footer_ticks_in_idle_and_working_and_clears_during_a_turn() {
    fn changed_goal_time(screen: &[u8]) -> Option<usize> {
        let screen = String::from_utf8_lossy(screen);
        let label = "Goal active · ";
        let mut times = screen.match_indices(label).filter_map(|(index, _)| {
            let start = index + label.len();
            let time = screen.get(start..start + 6)?;
            time.ends_with('s').then_some((start + time.len(), time))
        });
        let (_, first) = times.next()?;
        times.find_map(|(end, time)| (time != first).then_some(end))
    }

    let workspace = Workspace::new();
    let path = workspace.path("goal-footer.jsonl");
    let mut journal = noa_code_agent::SessionJournal::default();
    journal.set_goal(Some("Confirm six passing tests")).unwrap();
    journal
        .save(
            &path,
            &noa_code_agent::SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: "Goal fixture".into(),
                agent: None,
            },
            &[],
        )
        .unwrap();
    drop(journal);

    let hooks = hook_completing_during_edit(&workspace);
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("TERM", "xterm");
    let release = workspace.path("editor-opened");
    let mut step = 0;
    let result = drive_terminal(
        command,
        &[
            "--resume",
            path.to_str().unwrap(),
            "--trust-project-instructions",
            "--settings",
            &hooks,
        ],
        true,
        move |screen| {
            let (end, input) = match step {
                0 => (changed_goal_time(screen)?, "Continue working\r"),
                1 => {
                    let working = terminal_prompt(screen, "Working · /btw")?;
                    let end = changed_goal_time(&screen[working..])?;
                    (working + end, "/goal\r")
                }
                2 => {
                    let heading =
                        terminal_prompt(screen, "Goal active: Confirm six passing tests")?;
                    let end = terminal_prompt(&screen[heading..], "Tokens: 0")?;
                    (heading + end, "/goal clear\r")
                }
                3 => {
                    let screen = String::from_utf8_lossy(screen);
                    let (_, footer) = screen.rsplit_once("RUNNING")?;
                    if footer.contains("Goal active") || !footer.contains("Working · /btw") {
                        return None;
                    }
                    std::fs::write(&release, "").unwrap();
                    (0, "")
                }
                4 => {
                    let cleared =
                        terminal_prompt(screen, "Goal cleared: Confirm six passing tests")?;
                    let end = terminal_prompt(&screen[cleared..], "Enter send")?;
                    assert!(
                        terminal_prompt(&screen[cleared..cleared + end], "Goal active").is_none()
                    );
                    (cleared + end, "/exit\r")
                }
                _ => return None,
            };
            step += 1;
            Some((end, input.to_owned()))
        },
    );
    let (_, screen) = text(&result);
    assert!(result.status.success(), "{screen}");
    assert!(!screen.contains("Queued: /goal\r"), "{screen}");
    assert!(!screen.contains("Queued: /goal clear"), "{screen}");
    assert!(
        screen.contains("The worker completed its hook."),
        "{screen}"
    );
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert!(saved.context.goal.is_none());
}

#[test]
fn print_goal_status_is_local_without_model_access() {
    let workspace = Workspace::new();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args(["-p", "--output-format", "json", "/goal"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["local_command"], "goal");
    assert_eq!(reply["result"], "No goal set.");
    assert_eq!(reply["num_turns"], 0);
}

#[test]
fn print_goal_set_records_the_condition_before_starting_model_work() {
    let workspace = Workspace::new();
    let path = workspace.path("started-goal.jsonl");
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_API_KEY", "fixture")
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args([
            "-p",
            "--session",
            path.to_str().unwrap(),
            "/goal All tests in the fixture pass",
        ])
        .output()
        .unwrap();
    let (_, stderr) = text(&output);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr.contains("Goal active: All tests in the fixture pass"),
        "{stderr}"
    );
    let saved = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(
        saved.context.goal.as_deref(),
        Some("All tests in the fixture pass")
    );
    let prompt = noa_code_agent::response_text(&saved.messages[0].blocks);
    assert!(
        prompt.contains("Work toward this completion condition:\nAll tests in the fixture pass")
    );
    assert!(!prompt.contains("/goal"));
}

#[test]
fn print_goal_status_and_clear_preserve_the_saved_conversation() {
    let workspace = Workspace::new();
    let path = workspace.path("goal-session.jsonl");
    let mut journal = noa_code_agent::SessionJournal::default();
    journal.set_goal(Some("All tests pass")).unwrap();
    journal
        .save(
            &path,
            &noa_code_agent::SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: "Goal fixture".into(),
                agent: None,
            },
            &[],
        )
        .unwrap();
    drop(journal);
    let before = std::fs::read(&path).unwrap();
    let command = |prompt| {
        let output = noa_code_command(None, None)
            .current_dir(&workspace.0)
            .env("ANTHROPIC_API_KEY", "fixture")
            .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
            .args([
                "--resume",
                path.to_str().unwrap(),
                "-p",
                "--output-format",
                "json",
                prompt,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output).1);
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(reply["local_command"], "goal");
        assert_eq!(reply["num_turns"], 0);
        reply["result"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        command("/goal"),
        "Goal active: All tests pass\nElapsed: 0m 00s\nTokens: 0"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(command("/goal off"), "Goal cleared: All tests pass");
    let after = std::fs::read(&path).unwrap();
    assert!(after.starts_with(&before));
    assert!(
        noa_code_agent::Session::read(&path)
            .unwrap()
            .messages
            .is_empty()
    );
    assert_eq!(command("/goal"), "No goal set.");
}

#[test]
fn print_goal_reopens_achieved_status_and_exports_failed_evaluations() {
    use noa_code_agent::{GoalEvaluation, GoalVerdict, MessageLog, SessionConfig, SessionJournal};
    use noa_code_core::{Block, Message, Role, StopReason};

    let workspace = Workspace::new();
    let path = workspace.path("goal-results.jsonl");
    let mut journal = SessionJournal::default();
    journal
        .save(
            &path,
            &SessionConfig {
                cwd: workspace.0.clone(),
                provider: "anthropic".into(),
                model: "claude-sonnet-5-5".into(),
                effort: "medium".into(),
                permissions: "default".into(),
                compaction: false,
                system: "Goal fixture".into(),
                agent: None,
            },
            &[],
        )
        .unwrap();
    for (index, (condition, verdict, answer, reason)) in [
        (
            "Count the tests",
            GoalVerdict::Achieved,
            "Six tests passed.",
            "The count is six.",
        ),
        (
            "Run a removed suite",
            GoalVerdict::Impossible,
            "The suite was deleted.",
            "No suite remains.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        journal.set_goal(Some(condition)).unwrap();
        journal
            .append(
                &Message {
                    role: Role::User,
                    blocks: vec![Block::Text(condition.into())],
                },
                None,
            )
            .unwrap();
        journal
            .append(
                &Message {
                    role: Role::Assistant,
                    blocks: vec![Block::Text(answer.into())],
                },
                Some(&StopReason::EndTurn),
            )
            .unwrap();
        journal.complete(answer).unwrap();
        journal
            .record_goal_evaluation(
                (index + 1) * 2,
                &GoalEvaluation {
                    condition: condition.into(),
                    verdict,
                    reason: reason.into(),
                    elapsed_seconds: 65,
                    evaluated: 2,
                    tokens: 141,
                },
            )
            .unwrap();
    }
    drop(journal);
    let before = std::fs::read(&path).unwrap();
    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .env("ANTHROPIC_BASE_URL", "invalid fixture endpoint")
        .args([
            "--resume",
            path.to_str().unwrap(),
            "-p",
            "--output-format",
            "json",
            "/goal",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["num_turns"], 0);
    assert_eq!(
        reply["result"],
        "Goal achieved: Count the tests\nElapsed: 1m 05s\nTokens: 141\nTurns evaluated: 2\nLatest evaluation: The count is six."
    );

    let output = noa_code_command(None, None)
        .current_dir(&workspace.0)
        .args(["export", path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let export = text(&output).0;
    assert!(export.contains("### Goal achieved\n\n```text\nCount the tests\nThe count is six."));
    assert!(export.contains(
        "### Goal cleared as impossible\n\n```text\nRun a removed suite\nNo suite remains."
    ));
    assert!(
        export.find("### Goal achieved").unwrap() < export.find("The suite was deleted.").unwrap()
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
