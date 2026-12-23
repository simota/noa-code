use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::fake_anthropic::FakeAnthropic;
use crate::support::permission_fixtures::hook_permission_terminal;
use crate::support::permission_fixtures::pre_tool_use_ask_hook;
use crate::support::replies::reply;
use crate::support::replies::tool_batch;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use noa_code_core::file_lock::FileLock;
use serde_json::{Value, json};
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;

#[test]
fn attached_questionnaire_submits_choices_notes_and_custom_answers_and_restores_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "b7302100-186c-45ac-a1f2-7f08648056c2";
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&job)
        .unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({"sessionId":id,"id":&id[..8],"kind":"background","name":"Question fixture",
            "cwd":workspace.0,"startedAt":1})
        .to_string(),
    )
    .unwrap();
    let lock = std::fs::File::create(job.join("lock")).unwrap();
    let _lock = FileLock::exclusive(lock).unwrap();
    std::fs::write(job.join("activity"), "busy").unwrap();
    std::fs::write(job.join("input"), "").unwrap();
    std::fs::write(job.join("output"), "").unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("TERM", "xterm")
        .env("NO_COLOR", "1")
        .env("CLAUDE_AX_SCREEN_READER", "0")
        .env("NOA_TEST_TERMINAL_COLUMNS", "100")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
        .current_dir(&workspace.0);
    let active = job.clone();
    let mut stage = 0;
    let output = drive_terminal(command, &["attach", id], false, move |screen| {
        let (end, keys) = match stage {
            0 => (terminal_prompt(screen, "noa-code> ")?, "keep my draft"),
            1 => {
                let end = terminal_prompt(screen, "noa-code> keep my draft")?;
                let request = json!({"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[
                    {"question":"Which sections?","header":"Sections","multiSelect":true,
                        "options":[{"label":"Intro","description":"First section"},{"label":"End","description":"Last section"}]},
                    {"question":"What else?","header":"Extra","multiSelect":false,
                        "options":[{"label":"Index","description":"An index"},{"label":"Glossary","description":"A glossary"}]}
                ]}});
                std::fs::write(active.join("approval-question"), request.to_string()).unwrap();
                let mut output = std::fs::OpenOptions::new()
                    .append(true)
                    .open(active.join("output"))
                    .unwrap();
                writeln!(
                    output,
                    "{}",
                    json!({"type":"control_request","request_id":"question","request":request})
                )
                .unwrap();
                (end, "")
            }
            2 => (
                terminal_prompt(screen, "[Next]")?,
                "\x1b[<0;12;3M\x1b[<0;12;3m\x1b[<0;12;4M\x1b[<0;12;4mn",
            ),
            3 => (terminal_prompt(screen, "Notes › ")?, "Use short titles\r"),
            4 => (
                terminal_prompt(screen, "[Next]")?,
                "\x1b[<0;3;24M\x1b[<0;3;24m",
            ),
            5 => (
                terminal_prompt(screen, "Question 2 of 2 · Extra")?,
                "\x1b[<0;12;5M\x1b[<0;12;5m",
            ),
            6 => (terminal_prompt(screen, "Other › ")?, "Appendix\r"),
            7 => (terminal_prompt(screen, "noa-code> keep my draft")?, "\x1a"),
            _ => return None,
        };
        stage += 1;
        Some((end, keys.into()))
    });
    assert!(output.status.success(), "{}", text(&output).1);
    let reply: Value =
        serde_json::from_str(&std::fs::read_to_string(job.join("input")).unwrap()).unwrap();
    assert_eq!(reply["response"]["request_id"], "question");
    let response = &reply["response"]["response"];
    assert_eq!(response["behavior"], "allow");
    assert_eq!(
        response["updatedInput"]["answers"]["Which sections?"],
        "Intro, End"
    );
    assert_eq!(
        response["updatedInput"]["answers"]["What else?"],
        "Appendix"
    );
    assert_eq!(
        response["updatedInput"]["annotations"]["Which sections?"]["notes"],
        "Use short titles"
    );
}

#[test]
fn attached_terminal_reports_work_approval_question_and_completion() {
    attached_terminal_approval(false);
}

#[test]
fn attached_terminal_click_approves_the_displayed_request() {
    attached_terminal_approval(true);
}

#[test]
fn attached_terminal_displays_the_hook_source_before_approving_the_workers_tool() {
    let workspace = Workspace::new();
    let config = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "background-write",
            "write",
            json!({"path":"worker.txt","content":"Approved by attachment"}),
        )]),
        tool_batch([(
            "background-question",
            "AskUserQuestion",
            json!({"questions":[{
                "question":"Which fixture should the worker keep?",
                "header":"Fixture",
                "multiSelect":false,
                "options":[
                    {"label":"Text","description":"Keep the text"},
                    {"label":"Notes","description":"Keep the notes"}
                ]
            }]}),
        )]),
        reply("Background approval received.", "end_turn"),
    ]);
    let settings = json!({"hooks":{"PreToolUse":[{"matcher":"Write|AskUserQuestion","hooks":[
        pre_tool_use_ask_hook(Some("Review the background output."))
    ]}]}})
    .to_string();
    let command = || hook_permission_terminal(&workspace, &config, &server);
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--permission-mode",
            "acceptEdits",
            "--settings",
            &settings,
            "Write the background fixture.",
        ])
        .output()
        .unwrap();
    let (output, err) = text(&started);
    assert!(started.status.success(), "{err}");
    let id = output.split_whitespace().last().unwrap();
    let attached = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        terminal_sequence(
            command(),
            &["attach", id],
            &[
                ("[settings] Review the background output.", ""),
                ("nothing chosen", "\t"),
                ("Allow comment › ", "\r"),
                (
                    "[settings] Review the background output. · Question 1 of 1",
                    "",
                ),
                ("Keep the notes", "2"),
                ("Background approval received.", "\x1a"),
            ],
        )
    }));
    let stopped = command().args(["stop", id]).output().unwrap();
    let attached = attached.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(attached.status.success(), "{}", text(&attached).1);
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert_eq!(
        std::fs::read_to_string(workspace.path("worker.txt")).unwrap(),
        "Approved by attachment"
    );
    let requests = server.requests();
    let answer = requests[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|message| message["content"].as_array().unwrap())
        .find(|part| part["tool_use_id"] == "background-question")
        .unwrap();
    assert_eq!(
        answer["content"],
        "User answers\n- Which fixture should the worker keep? Notes"
    );
}

#[test]
fn attached_terminal_permission_comments_reach_the_background_model() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let server = FakeAnthropic::serving(vec![
        tool_batch([(
            "allowed-write",
            "write",
            json!({"path":"allowed.txt","content":"Approved"}),
        )]),
        tool_batch([(
            "denied-write",
            "write",
            json!({"path":"denied.txt","content":"Rejected"}),
        )]),
        reply("Both decisions received by the worker.", "end_turn"),
        tool_batch([(
            "empty-denial",
            "write",
            json!({"path":"uncommented.txt","content":"Do not write"}),
        )]),
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .current_dir(&workspace.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("NO_COLOR", "1")
            .env("CLAUDE_AX_SCREEN_READER", "0")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env("CLAUDE_CODE_DISABLE_MOUSE_CLICKS", "1");
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--settings",
            r#"{"permissions":{"ask":["Write(./allowed.txt)","Write(./denied.txt)","Write(./uncommented.txt)"]}}"#,
            "Write two fixture files after approval.",
        ])
        .output()
        .unwrap();
    let (output, err) = text(&started);
    assert!(started.status.success(), "{err}");
    let id = output.split_whitespace().last().unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        terminal_sequence(
            command(),
            &["attach", id],
            &[
                ("nothing chosen", "\t"),
                ("Allow comment › ", "Keep this fixture short.\x1b[Z"),
                ("Tab comment", "\t"),
                ("Keep this fixture short.", "\r"),
                ("Rejected", ""),
                ("nothing chosen", "\x1b[C\t"),
                ("Deny comment › ", "Summarize instead.\r"),
                ("Both decisions received by the worker.", ""),
                ("noa-code> ", "Check a refusal without a comment.\r"),
                ("Do not write", ""),
                ("nothing chosen", "\x1b[C\t"),
                ("Deny comment › ", "\r"),
                ("Turn interrupted.", "\x1a"),
            ],
        )
    }));
    let stopped = command().args(["stop", id]).output().unwrap();
    let attached = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    assert!(attached.status.success(), "{}", text(&attached).1);
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    assert_eq!(
        std::fs::read_to_string(workspace.path("allowed.txt")).unwrap(),
        "Approved"
    );
    assert!(!workspace.path("denied.txt").exists());
    assert!(!workspace.path("uncommented.txt").exists());
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    let result = |index: usize, id: &str| {
        requests[index]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().unwrap())
            .find(|part| part["tool_use_id"] == id)
            .unwrap()
    };
    let allowed = result(1, "allowed-write");
    assert_eq!(allowed["is_error"], false);
    let [output, note] = allowed["content"].as_array().unwrap().as_slice() else {
        panic!("expected write result followed by the comment: {allowed}");
    };
    assert!(output["text"].as_str().unwrap().contains("allowed.txt"));
    assert_eq!(
        note["text"],
        "User comment on approval: Keep this fixture short."
    );
    let denied = result(2, "denied-write");
    assert_eq!(denied["is_error"], true);
    assert!(
        denied["content"]
            .as_str()
            .unwrap()
            .contains("User denied this action: Summarize instead.")
    );
}

fn attached_terminal_approval(click: bool) {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "a12978df-ea8d-469d-804c-cac848030d23";
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&job)
        .unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({"sessionId":id,"id":&id[..8],"kind":"background","name":"Attached fixture",
            "cwd":workspace.0,"startedAt":1})
        .to_string(),
    )
    .unwrap();
    let lock = std::fs::File::create(job.join("lock")).unwrap();
    let _lock = FileLock::exclusive(lock).unwrap();
    std::fs::write(job.join("activity"), "busy").unwrap();
    std::fs::write(job.join("input"), "").unwrap();
    std::fs::write(job.join("output"), "").unwrap();
    std::fs::write(
        job.join("last-result.json"),
        json!({"id":"previous","failed":true,"scheduled":false}).to_string(),
    )
    .unwrap();
    let command = || {
        let mut command = noa_code_command(None, None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("TERM_PROGRAM", "ghostty")
            .env("TERM_PROGRAM_VERSION", "1.2.0")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .env("NO_COLOR", "1")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
            .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS")
            .env_remove("WT_SESSION")
            .env_remove("CLAUDE_CODE_DISABLE_TERMINAL_TITLE")
            .current_dir(&workspace.0);
        command
    };
    let active = job.clone();
    let working = "\x1b]7501;state=working:app=noa-code\x1b\\";
    let mut step = 0;
    let output = drive_terminal(command(), &["attach", id], false, move |screen| {
        let marker = [
            "\x1b]7501;?\x1b\\",
            working,
            if click {
                "[Allow] [Deny]"
            } else {
                "\x1b]7501;state=blocked:app=noa-code:kind=permission\x1b\\"
            },
            working,
            "\x1b]7501;state=blocked:app=noa-code:kind=question\x1b\\",
            working,
            "\x1b]7501;state=done:app=noa-code\x1b\\",
            "\x1b]9;4;0;0\x07",
        ]
        .get(step)
        .copied()?;
        let end = terminal_prompt(screen, marker)?;
        let append = |value: Value| {
            let mut output = std::fs::OpenOptions::new()
                .append(true)
                .open(active.join("output"))
                .unwrap();
            writeln!(output, "{value}").unwrap();
        };
        let keys = match step {
            0 => "\x1b]7501;?\x07",
            1 => {
                append(json!({"type":"control_request","request_id":"permission",
                    "request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"note.txt"}}}));
                ""
            }
            2 if click => "\x1b[<0;3;23M\x1b[<0;3;23m",
            2 => "y\r",
            3 => {
                append(json!({"type":"control_request","request_id":"question",
                    "request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{}}}));
                ""
            }
            4 => {
                append(json!({"type":"control_cancel_request","request_id":"question"}));
                ""
            }
            5 => {
                std::fs::write(active.join("active-subagents"), "").unwrap();
                std::fs::write(
                    active.join("last-result.json"),
                    json!({"id":"new","failed":false,"scheduled":false}).to_string(),
                )
                .unwrap();
                std::fs::write(active.join("activity"), "idle").unwrap();
                ""
            }
            6 => {
                std::fs::remove_file(active.join("active-subagents")).unwrap();
                ""
            }
            7 => "\x1a",
            _ => unreachable!(),
        };
        step += 1;
        Some((end, keys.into()))
    });
    assert!(output.status.success(), "{}", text(&output).1);
    let terminal = text(&output).1;
    assert!(
        terminal.contains("\x1b]2;Attached fixture\x1b\\"),
        "{terminal}"
    );
    assert!(
        terminal.contains("\x1b[23;2t\x1b]7501;state=clear\x1b\\"),
        "{terminal}"
    );
    assert!(!terminal.contains("state=error"), "{terminal}");
    assert_eq!(
        terminal.matches("\x1b]9;4;3;0\x07").count(),
        3,
        "{terminal}"
    );
    assert_eq!(
        terminal.matches("\x1b]9;4;0;0\x07").count(),
        3,
        "{terminal}"
    );
    let input = std::fs::read_to_string(job.join("input")).unwrap();
    let reply: Value = serde_json::from_str(&input).unwrap();
    assert_eq!(reply["response"]["request_id"], "permission");
    assert_eq!(reply["response"]["response"]["behavior"], "allow");

    std::fs::write(job.join("active-subagents"), "").unwrap();
    std::fs::write(
        state.path("settings.json"),
        r#"{"env":{"CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"1"},"terminalProgressBarEnabled":false}"#,
    )
    .unwrap();
    let disabled = terminal_sequence(command(), &["attach", id], &[("noa-code> ", "\x1a")]);
    assert!(disabled.status.success(), "{}", text(&disabled).1);
    assert!(!text(&disabled).1.contains("\x1b]7501;"));
    assert!(!text(&disabled).1.contains("\x1b]2;"));
    assert!(!text(&disabled).1.contains("\x1b]9;4;"));
}

#[test]
fn attached_turn_duration_tracks_config_changes_and_uses_the_worker_finish_time() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "494540da-9c0c-41c2-a336-f3bdf3ce40e8";
    let server = FakeAnthropic::answering(&[
        "Background answer with timing hidden.",
        "Background answer with timing shown.",
        "Standalone print answer.",
    ]);
    let command = || {
        let mut command = noa_code_command(Some(&server), None);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("XDG_STATE_HOME", &state.0)
            .env("TERM", "xterm")
            .env("TZ", "JST-9")
            .env("LC_ALL", "C")
            .env("NOA_TEST_TERMINAL_COLUMNS", "100")
            .current_dir(&workspace.0);
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--session-id",
            id,
            "--model",
            "claude-sonnet-5-5",
            "/autocompact",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let output = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[
            ("Auto-compact window", "/config showTurnDuration=false\r"),
            (
                "Set Show turn duration to false",
                "First background prompt.\r",
            ),
            (
                "Background answer with timing hidden.",
                "/config showTurnDuration=true timeFormat=24-hour-utc\r",
            ),
            (
                "Set Time format to 24-hour-utc",
                "Second background prompt.\r",
            ),
            ("elapsed · done ", "/config timeFormat=12-hour\r"),
            ("Set Time format to 12-hour", "\x0f"),
            ("Ctrl+O back", "q"),
            ("noa-code> ", "\x1a"),
        ],
        true,
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    let (hidden, shown) = screen.split_once("Set Show turn duration to true").unwrap();
    assert!(!hidden.contains("elapsed · done "), "{screen}");
    assert!(
        shown.contains("Background answer with timing shown."),
        "{screen}"
    );

    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let recorded = std::fs::read(job.join(format!("run-{run}/output"))).unwrap();
    let completed: Vec<_> = serde_json::Deserializer::from_slice(&recorded)
        .into_iter::<Value>()
        .map(Result::unwrap)
        .filter(|frame| frame["type"] == "result" && frame["stop_reason"] == "end_turn")
        .collect();
    assert_eq!(completed.len(), 2, "{completed:?}");
    assert_eq!(completed[0]["noa_show_turn_duration"], false);
    assert_eq!(completed[1]["noa_show_turn_duration"], true);
    assert_eq!(completed[1]["noa_time_format"], "24-hour-utc");
    let seconds = completed[1]["noa_completed_at_ms"].as_u64().unwrap() / 1000;
    let minute = format!("{:02}:{:02}", seconds / 3600 % 24, seconds / 60 % 60);
    assert!(
        shown.contains(&format!("elapsed · done {minute}Z")),
        "{screen}"
    );
    let transcript = shown.split_once("Set Time format to 12-hour").unwrap().1;
    assert!(
        transcript.contains("Assistant · claude-sonnet-5-5 · "),
        "{screen}"
    );
    assert!(
        transcript.contains(" AM") || transcript.contains(" PM"),
        "{screen}"
    );

    let output = command()
        .args([
            "-p",
            "--output-format",
            "json",
            "--model",
            "claude-sonnet-5-5",
            "Standalone print prompt.",
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output).1);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["result"], "Standalone print answer.");
    assert!(report.get("noa_completed_at_ms").is_none(), "{report}");
    assert!(report.get("noa_show_turn_duration").is_none(), "{report}");
    assert!(report.get("noa_time_format").is_none(), "{report}");
}
