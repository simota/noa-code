use crate::support::cli::noa_code_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;

#[test]
fn terminal_renderer_arrow_history_reaches_past_sessions_from_the_same_project() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let other = Workspace::new();
    save_history_prompt(
        &state,
        &workspace,
        "b5cee998-26ba-4eba-9828-02384c520551",
        "Earlier project session",
    );
    save_history_prompt(
        &state,
        &other,
        "c6fee998-26ba-4eba-9828-02384c520551",
        "Unrelated project session",
    );
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let before = std::fs::read(&path).unwrap();
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "draftXY\x1b[D\x1b[A"),
            ("› Latest prompt", "\x1b[A"),
            ("› Earlier prompt", "\x10"),
            ("› Earlier project session", "\x0e\x0e\x0e"),
            ("› draftXY", "Z"),
            ("› draftXZY", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Unrelated project session"), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn terminal_renderer_arrow_history_keeps_previous_prompts_across_clear() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let original = std::fs::read(&path).unwrap();
    let mut steps = VecDeque::from([
        ("Enter send", "Discard with the conversation\x03/clear\r"),
        ("Started a new conversation.", "\x1b[A"),
        ("› Latest prompt", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker.starts_with("Started a new") {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(std::fs::read(path).unwrap().starts_with(&original));
}

#[test]
fn terminal_renderer_arrow_history_restores_cleared_drafts_after_another_input() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"printf 'Blocked by fixture' >&2; exit 2"
    }]}]}})
    .to_string();
    let mut steps = VecDeque::from([
        (
            "Enter send",
            "left\x1b[200~記録\x1b[201~XY\x1b[D\x03\x1b[AZ",
        ),
        ("› left記録XZY", "\x03Block this prompt\r"),
        ("Original prompt: Block this prompt", "\x1b[A"),
        ("› Block this prompt", "\x1b[A"),
        ("› left記録XZY", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker.starts_with("Original prompt:") {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Original prompt: left記録"), "{screen}");
}

#[test]
fn terminal_renderer_history_search_cycles_scope_and_accepts_without_sending() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let other = Workspace::new();
    save_history_prompt(
        &state,
        &other,
        "b5cee998-26ba-4eba-9828-02384c520551",
        "Inspect the archive\nTrace 日本語-981",
    );
    save_history_prompt(
        &state,
        &workspace,
        "c6fee998-26ba-4eba-9828-02384c520551",
        "Compare the local trace 日本語-981",
    );
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let before = std::fs::read(&path).unwrap();
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "keepXY\x1b[D\x12"),
            ("Prompt history · This session", "日本語-981"),
            ("› 日本語-981", "\x13"),
            ("Compare the local trace 日本語-981", "\x13"),
            ("Prompt history · All projects", "\x15Inspect"),
            ("Inspect the archive Trace 日本語-981", "\r"),
            ("› Trace 日本語-981", "\x03keepXY\x1b[D\x12"),
            ("Prompt history · This session", "\x1b"),
            ("› keepXY", "Z"),
            ("› keepXZY", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let (session, project) = screen.split_once("Prompt history · This project").unwrap();
    assert!(!session.contains("Compare the local trace"), "{screen}");
    let (project, _) = project.split_once("Prompt history · All projects").unwrap();
    assert!(!project.contains("Inspect the archive"), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn classic_history_search_cycles_matches_and_executes_the_selected_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let other = Workspace::new();
    save_history_prompt(
        &state,
        &other,
        "b5cee998-26ba-4eba-9828-02384c520551",
        "Inspect the archive\nTrace 日本語-981",
    );
    let (mut command, path) = selection_reply(&state, &workspace, "Previous answer");
    command.env_remove("CLAUDE_CODE_NO_FLICKER");
    let hooks = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat > received.json; printf 'Paused before model call' >&2; exit 2"
    }]}]}}).to_string();
    let mut steps = VecDeque::from([
        ("Enter send", "keepXY\x1b[D\x12"),
        ("History search", "1981\x03"),
        ("› keepXY", "Z\x12"),
        ("History search", "prompt"),
        ("› Latest prompt", "\x12"),
        ("› Earlier prompt", "\x1b"),
        ("Enter send", "\x03\x12"),
        ("History search", "日本語-981"),
        ("› Trace 日本語-981", "\r"),
        ("Paused before model call", "\x04\x04"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "Paused before model call" {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(without_sgr(&screen).contains("› keepXZY"), "{screen}");
    let event: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("received.json")).unwrap()).unwrap();
    assert_eq!(event["prompt"], "Inspect the archive\nTrace 日本語-981");
}

fn save_history_prompt(state: &Workspace, workspace: &Workspace, id: &str, prompt: &str) {
    let directory = state.path("noa-code/sessions").join(id);
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("interactive.jsonl");
    save_focus_fixture(&path, workspace);
    let mut log = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(
        log,
        "{}\n{}",
        json!({"message":{"role":"user","blocks":[{"type":"text","text":prompt}]}}),
        json!({"message":{"role":"assistant","blocks":[{"type":"text","text":"Archive inspected"}]},"stop":"end_turn"}),
    )
    .unwrap();
}

#[test]
fn attached_chat_history_search_recalls_a_saved_prompt_into_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "e2ab5d91-5b2c-4c23-8b64-938589c94ffc";
    let prompt = "Review the archived log";
    save_history_prompt(&state, &workspace, id, prompt);
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let before = std::fs::read(&path).unwrap();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&job)
        .unwrap();
    std::fs::write(
        job.join("job.json"),
        json!({"id":&id[..8],"sessionId":id,"kind":"background","cwd":workspace.0}).to_string(),
    )
    .unwrap();
    std::fs::write(
        state.path(".claude.json"),
        json!({"projects":{
            workspace.0.to_str().unwrap(): {"hasTrustDialogAccepted":true}
        }})
        .to_string(),
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .current_dir(&workspace.0)
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm");
    let output = terminal_sequence(
        command,
        &["attach", id],
        &[
            ("noa-code> ", "draft\x12"),
            ("Prompt history · This session", "archived"),
            ("noa-code> archived", "\t"),
            ("noa-code> Review the archived log", "\x1b[D\x03\x1b[AZ"),
            ("noa-code> Review the archived loZg", "\x03\x04"),
            ("Press Ctrl+D again to return to agents", "\x04"),
            ("Background sessions", "\x1b"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn working_chat_history_search_retains_selection_when_the_running_turn_ends() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[
          {"context":"Chat","bindings":{"f8":"history:search"}},
          {"context":"HistorySearch","bindings":{"ctrl+x g":"historySearch:cycleScope"}}
        ]}"#,
    )
    .unwrap();
    let mut steps = VecDeque::from([
        ("Working · /btw", "\x1b[19~"),
        ("Prompt history · This session", "\x18gEarlier"),
        ("› Earlier\r\n", ""),
        ("The worker completed its hook.", "\r"),
        ("› Earlier prompt\r\n", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
            "Hold the current turn",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "› Earlier\r\n" {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            } else if marker == "The worker completed its hook." {
                end += terminal_prompt(&screen[end..], "› Earlier\r\n")?;
                end += terminal_prompt(&screen[end..], "Enter or Tab recall")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Prompt history · This project"), "{screen}");
    assert!(
        !screen.contains("Original prompt: Earlier prompt"),
        "{screen}"
    );
}
