use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::diff_fixtures::linked_worktree_with_diff;
use crate::support::diff_fixtures::start_attached_diff_worker;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn terminal_renderer_cleans_invisible_characters_before_delivering_the_prompt() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let settings = json!({"hooks":{"UserPromptSubmit":[{"hooks":[{
        "type":"command","command":"cat > submitted.json; printf 'Fixture received the prompt' >&2; exit 2",
    }]}]}}).to_string();
    let expected = "Explain می\u{200c}خواهم and 👩\u{200d}💻";
    let input = format!("\x1b[200~{expected}\u{200b}\u{202e}\u{e0061}\x1b[201~\r");
    let mut submitted = false;
    let output = drive_terminal(
        diff_panel_command(&workspace, &state),
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &settings,
        ],
        true,
        move |screen| {
            if !submitted {
                let end = terminal_prompt(screen, "Enter send")?;
                submitted = true;
                return Some((end, input.clone()));
            }
            let captured = terminal_prompt(screen, "Fixture received the prompt")?;
            let ready = terminal_prompt(&screen[captured..], "Enter send")?;
            Some((captured + ready, "/exit\r".into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Removed 3 invisible characters from your prompt"),
        "{screen}"
    );
    let data: Value =
        serde_json::from_slice(&std::fs::read(workspace.path("submitted.json")).unwrap()).unwrap();
    assert_eq!(data["prompt"], expected);
}

#[test]
fn terminal_renderer_requires_enter_again_for_a_cleaned_command() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let output = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &["--trust-project-instructions", "--model", "sonnet"],
        &[
            ("Enter send", "\x1b[200~\u{200b}\x1b[201~\r"),
            ("nothing left to send", "\x1b[200~\u{200b}/exit\x1b[201~\r"),
            ("review and press Enter to send", "\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("review and press Enter to send"),
        "{screen}"
    );
    assert!(!screen.contains("Model request failed"), "{screen}");
}

#[test]
fn working_chat_cleans_queued_prompts_and_leaves_cleaned_commands_for_review() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let mut steps = VecDeque::from([
        ("Working · /btw", "\x1b[200~\u{200b}/clear\x1b[201~\r"),
        (
            "review and press Enter to send",
            "\x7f\x7f\x7f\x7f\x7f\x7f\x1b[200~Fol\u{200b}lowup\x1b[201~\r",
        ),
        ("Queued: Followup", ""),
        ("Enter send", "/exit\r"),
    ]);
    let output = drive_terminal(
        diff_panel_command(&workspace, &state),
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "Hold prompt",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            if keys.is_empty() {
                std::fs::write(&release, "").unwrap();
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Removed 1 invisible character from your prompt"),
        "{screen}"
    );
    assert!(screen.contains("Queued: Followup"), "{screen}");
    assert!(!screen.contains("Queued: /clear"), "{screen}");
}

#[test]
fn terminal_renderer_puts_a_cleaned_positional_command_in_the_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let output = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "\u{200b}/exit",
        ],
        &[("› /exit", "\r")],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("review and press Enter to send"),
        "{screen}"
    );
    assert!(!screen.contains("Model request failed"), "{screen}");
}

#[test]
fn terminal_renderer_plain_prompt_requires_confirmation_after_invisible_cleanup() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let output = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &[
            "--plain",
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[("noa-code> ", "\u{200b}/exit\r"), ("noa-code> /exit", "\r")],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("review and press Enter to send"),
        "{screen}"
    );
    assert!(!screen.contains("Model request failed"), "{screen}");
}

#[test]
fn attached_chat_requires_enter_again_for_a_cleaned_command() {
    let state = Workspace::new();
    let repository = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2048";
    linked_worktree_with_diff(&repository, &workspace);
    let settings = hook_completing_during_edit(&workspace);
    let command = || diff_panel_command(&workspace, &state);
    start_attached_diff_worker(command(), id, &settings);
    let output = terminal_sequence_with_stdout(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "\x1b[200~\u{200b}/detach\x1b[201~\r"),
            ("review and press Enter to send", "\r"),
        ],
        true,
    );
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("review and press Enter to send"),
        "{screen}"
    );
}
