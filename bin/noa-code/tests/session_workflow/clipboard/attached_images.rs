use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::diff_fixtures::start_attached_diff_worker;
use crate::support::renderer_fixtures::with_clipboard_fixture;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

#[test]
fn working_chat_sends_a_queued_clipboard_image_in_the_next_turn() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2049";
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command",
        "command":"cat >/dev/null; if [ ! -f first-turn ]; then touch first-turn; i=0; while [ ! -f next-turn ] && [ \"$i\" -lt 250 ]; do sleep 0.02; i=$((i + 1)); done; printf '%s\\n' '{\"decision\":\"block\",\"reason\":\"Release the queued image\"}'; fi",
    }]}]}})
    .to_string();
    let mut command = diff_panel_command(&workspace, &state);
    let image = with_clipboard_fixture(&mut command, &state);
    let release = workspace.path("next-turn");
    let mut steps = VecDeque::from([
        ("Enter send", "First turn\r"),
        ("Working · /btw", "Inspect \x16\x17now \x19\r"),
    ]);
    let mut released = false;
    let output = drive_terminal(
        command,
        &[
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
        ],
        true,
        move |screen| {
            if let Some((expected, input)) = steps.front().copied() {
                let end = terminal_prompt(screen, expected)?;
                steps.pop_front();
                return Some((end, input.to_owned()));
            }
            if !released {
                terminal_prompt(screen, "Queued: Inspect now [Image #1]")?;
                std::fs::write(&release, "").unwrap();
                released = true;
            }
            let failed = terminal_prompt(screen, "Failed  Model request failed")?;
            let ready = terminal_prompt(&screen[failed..], "● Failed · workspace-write")?;
            Some((failed + ready, "/exit\r".into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let session = noa_code_agent::Session::read(&path).unwrap();
    let prompts = session
        .messages
        .iter()
        .filter(|message| message.has_user_input())
        .collect::<Vec<_>>();
    assert_eq!(prompts.len(), 1, "{screen}");
    assert!(prompts[0].blocks.contains(&Block::Image(image)));
    assert_eq!(
        session.task_inputs.iter().flatten().next().unwrap().text,
        "Inspect now [Image #1]"
    );
}

#[test]
fn attached_terminal_sends_a_clipboard_image_as_structured_worker_input() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2048";
    let settings = hook_completing_during_edit(&workspace);
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &settings);
    let mut attached = command();
    let image = with_clipboard_fixture(&mut attached, &state);
    let output = terminal_sequence_with_stdout(
        attached,
        &["attach", id],
        &[
            ("noa-code> ", "\x1bv"),
            ("[Image #1]", "Inspect this.\r"),
            ("Message queued.", "/detach\r"),
        ],
        true,
    );
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let input = std::fs::read_to_string(job.join(format!("run-{run}/input"))).unwrap();
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let frame: Value = serde_json::from_str(input.lines().last().unwrap()).unwrap();
    assert_eq!(
        frame["message"]["content"],
        json!([
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":image.base64()}},
            {"type":"text","text":"Inspect this."},
        ])
    );
}

#[test]
fn attached_terminal_yank_keeps_cut_images_in_the_worker_frame() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2073";
    let settings = hook_completing_during_edit(&workspace);
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &settings);
    let mut attached = command();
    let image = with_clipboard_fixture(&mut attached, &state);
    let output = terminal_sequence_with_stdout(
        attached,
        &["attach", id],
        &[
            ("noa-code> ", "Check \x16\x17now \x19"),
            ("Check now [Image #1]", " here\r"),
            ("Message queued.", "/detach\r"),
        ],
        true,
    );
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let input = std::fs::read_to_string(job.join(format!("run-{run}/input"))).unwrap();
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let frame: Value = serde_json::from_str(input.lines().last().unwrap()).unwrap();
    assert_eq!(
        frame["message"]["content"],
        json!([
            {"type":"text","text":"Check now "},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":image.base64()}},
            {"type":"text","text":" here"},
        ])
    );
}

#[test]
fn attached_chat_recalls_clipboard_images_after_reattaching_and_queues_them_in_order() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2050";
    std::fs::write(
        workspace.path("hold-clipboard-recall.sh"),
        r#"cat >/dev/null
i=0
while [ ! -f release-recall ] && [ "$i" -lt 400 ]; do
    sleep 0.02
    i=$((i + 1))
done
printf '%s\n' '{"decision":"block","reason":"Clipboard recall fixture finished."}'
"#,
    )
    .unwrap();
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"sh ./hold-clipboard-recall.sh",
    }]}]}})
    .to_string();
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &hooks);

    let mut first = command();
    let image = with_clipboard_fixture(&mut first, &state);
    let queued = terminal_sequence_with_stdout(
        first,
        &["attach", id],
        &[
            ("noa-code> ", "一つ目 \x16 after\r"),
            ("Message queued.", "/detach\r"),
        ],
        true,
    );
    assert!(queued.status.success(), "{}", text(&queued).1);
    let mut second = command();
    with_clipboard_fixture(&mut second, &state);
    let queued = terminal_sequence_with_stdout(
        second,
        &["attach", id],
        &[
            ("noa-code> ", "二つ目 \x16\r"),
            ("Message queued.", "/detach\r"),
        ],
        true,
    );
    assert!(queued.status.success(), "{}", text(&queued).1);

    let output = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "tail\x1b[A"),
            ("Queued input returned to the draft.", " edited\r"),
            ("Message queued.", "/detach\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");

    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let input = std::fs::read_to_string(job.join(format!("run-{run}/input"))).unwrap();
    let log = std::fs::read_to_string(job.join(format!("run-{run}/output"))).unwrap();
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);

    let frames = input
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let original = frames
        .iter()
        .filter(|frame| frame["type"] == "user")
        .collect::<Vec<_>>();
    assert_eq!(original.len(), 4, "{screen}");
    assert_eq!(
        original[1]["noa_clipboard"]["text"],
        "一つ目 [Image #1] after"
    );
    assert_eq!(original[2]["noa_clipboard"]["text"], "二つ目 [Image #1]");
    assert_eq!(
        original[3]["noa_clipboard"]["text"],
        "一つ目 [Image #1] after\n二つ目 [Image #2]\ntail edited"
    );
    let image = json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":image.base64()}});
    assert_eq!(
        original[3]["message"]["content"],
        json!([
            {"type":"text","text":"一つ目 "}, image,
            {"type":"text","text":" after\n二つ目 "}, image,
            {"type":"text","text":"\ntail edited"},
        ])
    );
    let request = frames
        .iter()
        .find(|frame| frame["request"]["subtype"] == "noa_recall_queue")
        .unwrap();
    let response = log
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|frame| frame["response"]["request_id"] == request["request_id"])
        .unwrap();
    let entries = response["response"]["response"]["recalled"]
        .as_array()
        .unwrap();
    assert_eq!(entries.len(), 2, "{screen}");
    assert!(entries.iter().all(|entry| entry["inputOffset"].is_u64()));
    assert!(
        !response
            .to_string()
            .contains(image["source"]["data"].as_str().unwrap())
    );
}

#[test]
fn working_chat_restores_clipboard_images_after_interrupting_a_submit_hook() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2051";
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat >/dev/null; if [ ! -f entered-hook ]; then touch entered-hook; sleep 8; fi",
    }]}]}}).to_string();
    let mut command = diff_panel_command(&workspace, &state);
    let image = with_clipboard_fixture(&mut command, &state);
    let entered = workspace.path("entered-hook");
    let mut steps = VecDeque::from([
        ("Enter send", "Before \x16 after\r"),
        ("Working · /btw", "\x03"),
        ("Before [Image #1] after", "\x18\r"),
        ("● Failed · workspace-write", "/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            let end = if marker == "Before [Image #1] after" {
                end + terminal_prompt(&screen[end..], "Enter send")?
            } else {
                end
            };
            if marker == "Working · /btw" {
                let until = Instant::now() + Duration::from_secs(2);
                while !entered.is_file() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(entered.is_file(), "prompt hook did not start");
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let messages = saved
        .messages
        .iter()
        .filter(|message| message.has_user_input())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 1, "{screen}");
    assert!(messages[0].blocks.contains(&Block::Image(image)));
}

#[test]
fn plain_clipboard_preserves_text_and_image_order_in_both_scrolling_modes() {
    use noa_code_core::Block;

    for (mode, prefix) in [("--plain", "noa-code> "), ("--ax-screen-reader", "you: ")] {
        let state = Workspace::new();
        let workspace = Workspace::new();
        let id = "286715fb-4698-41e3-89ff-adede1ab2052";
        let mut command = diff_panel_command(&workspace, &state);
        command.env("CLAUDE_AX_STARTUP_QUIET_MS", "0");
        let image = with_clipboard_fixture(&mut command, &state);
        let mut stage = 0;
        let output = drive_terminal(
            command,
            &[
                mode,
                "--session-id",
                id,
                "--trust-project-instructions",
                "--model",
                "sonnet",
            ],
            true,
            move |screen| {
                let (end, keys) = match stage {
                    0 => (terminal_prompt(screen, prefix)?, "Inspect\t\x16"),
                    1 => (terminal_prompt(screen, "[Image #1]")?, "\x7f\x1f tail\r"),
                    2 => {
                        let failed = terminal_prompt(screen, "Model request failed")?;
                        (
                            failed + terminal_prompt(&screen[failed..], prefix)?,
                            "Literal \x16\x7f[Image #2]\r",
                        )
                    }
                    3 => {
                        let failed = terminal_prompt(screen, "Model request failed")?;
                        (
                            failed + terminal_prompt(&screen[failed..], prefix)?,
                            "/exit\r",
                        )
                    }
                    _ => return None,
                };
                stage += 1;
                Some((end, keys.to_owned()))
            },
        );
        let screen = text(&output).1;
        assert!(output.status.code().is_some(), "{mode}: {screen}");
        assert!(!screen.contains("\x1b[?1049h"), "{mode}: {screen}");
        let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
        let saved = noa_code_agent::Session::read(&path).unwrap();
        let prompts = saved
            .messages
            .iter()
            .filter(|message| message.has_user_input())
            .collect::<Vec<_>>();
        assert_eq!(prompts.len(), 2, "{mode}: {screen}");
        let first = &prompts[0].blocks;
        assert!(
            matches!(&first[first.len() - 3], Block::Text(text) if text.ends_with("Inspect\t"))
        );
        assert_eq!(first[first.len() - 2], Block::Image(image));
        assert_eq!(first[first.len() - 1], Block::Text(" tail".into()));
        assert!(
            matches!(prompts[1].blocks.as_slice(), [Block::Text(text)] if text.ends_with("Literal [Image #2]"))
        );
    }
}
