use crate::support::cli::text;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;

#[test]
fn terminal_transcript_search_jumps_between_matches_and_cancels_without_moving() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let history = format!(
        "First {}mix界\n{}Last MIX界\n{}Cancel destination",
        "x".repeat(72),
        "Earlier text\n".repeat(30),
        "Later text\n".repeat(30)
    );
    let (command, path) = selection_reply(&state, &workspace, &history);
    let before = std::fs::read(&path).unwrap();
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "draft text\x0f"),
            ("Ctrl+O back", "g/"),
            ("Find /", "MIX界"),
            ("Find / MIX界 · 1/2", "\r"),
            ("n/N matches · 1/2", "n"),
            ("n/N matches · 2/2", "n"),
            ("n/N matches · 1/2", "N"),
            ("n/N matches · 2/2", "/missing term"),
            ("Find / missing term · No matches", "\x1b"),
            ("n/N matches · 2/2", "/Cancel destination"),
            ("Find / Cancel destination · 1/1", "\x1b"),
            ("n/N matches · 2/2", "N"),
            ("n/N matches · 1/2", "q"),
            ("draft text", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let after_cancel = screen
        .rsplit_once("Find / Cancel destination · 1/1")
        .unwrap()
        .1;
    let after_cancel = after_cancel.split_once("n/N matches · 2/2").unwrap().0;
    assert!(after_cancel.contains("Last MIX界"), "{after_cancel}");
    assert!(
        !after_cancel.contains("Cancel destination"),
        "{after_cancel}"
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}
