use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::with_clipboard_fixture;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;

#[test]
fn terminal_renderer_restores_consecutive_cuts_and_cycles_earlier_text() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2072";
    let output = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &[
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[
            (
                "Enter send",
                "alpha src/utils/foo.ts\x17!\x17Keep \x19\x1by\n次の行\x15\x15\x19\x01\x0b\x19\r",
            ),
            ("● Failed · workspace-write", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let session = noa_code_agent::Session::read(&path).unwrap();
    assert_eq!(
        session.task_inputs.iter().flatten().next().unwrap().text,
        "alpha Keep src/utils/foo.ts\n次の行"
    );
}

#[test]
fn terminal_renderer_sends_a_clipboard_image_between_text_blocks() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2047";
    let mut command = diff_panel_command(&workspace, &state);
    let image = with_clipboard_fixture(&mut command, &state);
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[
            (
                "Enter send",
                "before after\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x16",
            ),
            ("before [Image #1]after", "\x7f\x1f\r"),
            ("● Failed · workspace-write", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let session = noa_code_agent::Session::read(&path).unwrap();
    let blocks = &session
        .messages
        .iter()
        .find(|message| message.has_user_input())
        .unwrap()
        .blocks;
    assert!(matches!(&blocks[blocks.len() - 3], Block::Text(text) if text.ends_with("before ")));
    assert_eq!(blocks[blocks.len() - 2], Block::Image(image));
    assert_eq!(blocks[blocks.len() - 1], Block::Text("after".into()));
}

#[test]
fn terminal_renderer_recalls_sent_clipboard_images_in_resumed_and_project_history() {
    use noa_code_core::Block;

    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "286715fb-4698-41e3-89ff-adede1ab2057";
    let mut command = diff_panel_command(&workspace, &state);
    let image = with_clipboard_fixture(&mut command, &state);
    let first = terminal_sequence_with_stdout(
        command,
        &[
            "--session-id",
            id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[
            ("Enter send", "Inspect [Image #1] \x16 and found\x16\r"),
            ("● Failed · workspace-write", "/exit\r"),
        ],
        true,
    );
    assert!(first.status.code().is_some(), "{}", text(&first).1);
    let resumed = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &["--resume", id, "--trust-project-instructions"],
        &[
            ("Enter send", "\x1b[A"),
            (
                "› Inspect [Image #1] [Image #1] and found[Image #2]",
                "\x7f again\r",
            ),
            ("● Failed · workspace-write", "\x12"),
            ("Prompt history · This session", "found again"),
            ("› found again", "\r"),
            (
                "› Inspect [Image #1] [Image #1] and found again",
                " inline\r",
            ),
            ("● Failed · workspace-write", "/exit\r"),
        ],
        true,
    );
    let screen = text(&resumed).1;
    assert!(resumed.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let prompts = saved
        .messages
        .iter()
        .filter(|message| message.has_user_input())
        .collect::<Vec<_>>();
    assert_eq!(prompts.len(), 3, "{screen}");
    for (prompt, tail) in prompts[1..]
        .iter()
        .zip([" and found again", " and found again inline"])
    {
        assert_eq!(
            prompt.blocks,
            [
                Block::Text("Inspect [Image #1] ".into()),
                Block::Image(image.clone()),
                Block::Text(tail.into())
            ],
            "{screen}"
        );
    }

    let next_id = "286715fb-4698-41e3-89ff-adede1ab2058";
    let searched = terminal_sequence_with_stdout(
        diff_panel_command(&workspace, &state),
        &[
            "--session-id",
            next_id,
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[
            ("Enter send", "\x12"),
            ("Prompt history · This session", "\x13"),
            ("Prompt history · This project", "again inline"),
            ("› again inline", "\r"),
            (
                "› Inspect [Image #1] [Image #1] and found again inline",
                " via search\r",
            ),
            ("● Failed · workspace-write", "/exit\r"),
        ],
        true,
    );
    let screen = text(&searched).1;
    assert!(searched.status.code().is_some(), "{screen}");
    let path = state.path(&format!("noa-code/sessions/{next_id}/interactive.jsonl"));
    let saved = noa_code_agent::Session::read(&path).unwrap();
    let prompt = saved
        .messages
        .iter()
        .find(|message| message.has_user_input())
        .unwrap();
    assert!(
        matches!(prompt.blocks.as_slice(), [Block::Text(prefix), Block::Image(restored), Block::Text(tail)]
            if prefix.ends_with("Inspect [Image #1] ") && *restored == image && tail == " and found again inline via search"),
        "{screen}"
    );
}
