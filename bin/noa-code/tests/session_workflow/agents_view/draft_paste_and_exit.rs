use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::diff_fixtures::diff_panel_command;
use crate::support::renderer_fixtures::with_clipboard_fixture;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};

#[test]
fn agents_view_confirms_escape_before_clearing_and_restores_the_draft_at_the_cursor() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .env(
            "VISUAL",
            "sh -c 'cp -- \"$1\" captured-draft; printf verified-draft > \"$1\"' editor",
        )
        .current_dir(&workspace.0);
    let output = terminal_sequence(
        command,
        &["agents"],
        &[
            ("New task › ", "original"),
            ("New task › original", "\x1b"),
            ("Esc again to clear", "\x1b"),
            (
                "Ctrl+Y to restore",
                "new-tail\x1b[D\x1b[D\x1b[D\x1b[D\x19\x07",
            ),
            ("New task › verified-draft", "\x03\x03"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        std::fs::read(workspace.path("captured-draft")).unwrap(),
        b"new-originaltail"
    );
}

#[test]
fn agents_view_yanks_text_removed_by_line_and_word_shortcuts() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    for (keys, expected) in [
        (
            "alpha beta\x1b[D\x1b[D\x1b[D\x1b[D\x0bnew \x19",
            "alpha new beta",
        ),
        (
            "alpha beta\x1b[D\x1b[D\x1b[D\x1b[D\x15new \x19",
            "new alpha beta",
        ),
        (
            "one two/three four\x17\x17new-\x19",
            "one new-two/three four",
        ),
        (
            "first\x0asecond\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x0b\x0breplaced\x19",
            "firstreplaced\nsecond",
        ),
        ("first\x0asecond\x1b[D\x1b[D\x1b[D\x15", "first\nond"),
        ("cleared\x03new \x19", "new cleared"),
        ("alpha beta\x17!\x17Keep \x19\x1by", "alpha Keep beta"),
    ] {
        let mut command = noa_code_command(None, None);
        command
            .env("XDG_STATE_HOME", &state.0)
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .env(
                "VISUAL",
                "sh -c 'cp -- \"$1\" captured-draft; printf verified-draft > \"$1\"' editor",
            )
            .current_dir(&workspace.0);
        let output = terminal_sequence(
            command,
            &["agents"],
            &[
                ("New task › ", &format!("{keys}\x07")),
                ("New task › verified-draft", "\x03\x03"),
            ],
        );
        let screen = text(&output).1;
        assert!(output.status.success(), "{screen}");
        assert_eq!(
            std::fs::read(workspace.path("captured-draft")).unwrap(),
            expected.as_bytes(),
            "{keys:?}"
        );
    }
}

#[test]
fn agents_view_collapses_large_pastes_but_dispatches_the_complete_prompt() {
    let content = format!("\tbegin {} end  ", "藍".repeat(46_000));
    let paste = format!("Inspect \x1b[200~{content}\x1b[201~");
    let frame = agent_view_dispatches_pasted_prompt(&[
        ("New task › ", &paste),
        ("New task › Inspect [Pasted text #1]", " please\r"),
        ("Background session ", "\x1b"),
    ]);
    assert!(
        frame["message"]["content"]
            .as_str()
            .is_some_and(|prompt| prompt == format!("Inspect {content} please"))
    );
}

#[test]
fn agents_view_repeating_the_same_multiline_paste_reveals_it_for_editing() {
    let paste = "\x1b[200~one\n\ttwo\nthree\nend-four\x1b[201~";
    let first = format!("Inspect {paste}");
    let frame = agent_view_dispatches_pasted_prompt(&[
        ("New task › ", &first),
        ("New task › Inspect [Pasted text #1]", paste),
        ("New task › end-four", "\x7fZ\r"),
        ("Background session ", "\x1b"),
    ]);
    assert_eq!(
        frame["message"]["content"],
        "Inspect one\n\ttwo\nthree\nend-fouZ"
    );
}

fn agent_view_dispatches_pasted_prompt(steps: &[(&str, &str)]) -> Value {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || diff_panel_command(&workspace, &state);
    let output = terminal_sequence_with_stdout(
        command(),
        &[
            "agents",
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        steps,
        true,
    );
    assert!(output.status.success(), "{}", text(&output).1);
    let list = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let rows: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let id = rows[0]["sessionId"].as_str().unwrap();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let run = std::fs::read_to_string(job.join("current")).unwrap();
    let input = std::fs::read_to_string(job.join(format!("run-{run}/input"))).unwrap();
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    serde_json::from_str(input.trim_end()).unwrap()
}

#[test]
fn agents_view_yanks_cleared_images_as_repeatable_attachments() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || diff_panel_command(&workspace, &state);
    let mut agents = command();
    let image = with_clipboard_fixture(&mut agents, &state);
    let output = terminal_sequence_with_stdout(
        agents,
        &[
            "agents",
            "--trust-project-instructions",
            "--model",
            "sonnet",
        ],
        &[
            ("New task › ", "Inspect \x16"),
            ("Inspect [Image #1]", "\x1b"),
            ("Esc again to clear", "\x1b"),
            ("Ctrl+Y to restore", "Please \x19 and \x19 again\r"),
            ("Background session ", "\x1b"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let list = command()
        .args(["agents", "--json", "--all"])
        .output()
        .unwrap();
    let rows: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let id = rows[0]["sessionId"].as_str().unwrap();
    let job = state.path(&format!("noa-code/background-sessions/{id}"));
    let generation = std::fs::read_to_string(job.join("current")).unwrap();
    let input = std::fs::read_to_string(job.join(format!("run-{generation}/input"))).unwrap();
    let stop = command().args(["stop", id]).output().unwrap();
    assert!(stop.status.success(), "{}", text(&stop).1);
    let frame: Value = serde_json::from_str(input.trim_end()).unwrap();
    let attachment = json!({"type":"image", "source":{
        "type":"base64", "media_type":image.media_type(), "data":image.base64(),
    }});
    assert_eq!(
        frame["noa_clipboard"]["text"],
        "Please Inspect [Image #1] and Inspect [Image #2] again"
    );
    assert_eq!(
        frame["message"]["content"],
        json!([
            {"type":"text", "text":"Please Inspect "},
            attachment,
            {"type":"text", "text":" and Inspect "},
            attachment,
            {"type":"text", "text":" again"},
        ])
    );
}

#[test]
fn agents_view_distinguishes_delete_from_exit_on_control_d() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("TERM", "xterm")
        .env(
            "VISUAL",
            "sh -c 'cp -- \"$1\" captured-draft; printf verified-draft > \"$1\"' editor",
        )
        .current_dir(&workspace.0);
    let output = terminal_sequence(
        command,
        &["agents"],
        &[
            ("New task › ", "\x04"),
            (
                "Press Ctrl+D again to exit",
                "fixture\x1b[D\x1b[D\x1b[D\x04\x07",
            ),
            ("New task › verified-draft", "\x03\x04\x04"),
        ],
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        std::fs::read(workspace.path("captured-draft")).unwrap(),
        b"fixtre",
        "{screen}"
    );
}

#[test]
fn agents_view_exit_aliases_close_the_dispatch_without_starting_a_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm");
        command
    };
    for input in ["/exit\r", "/quit\r", "/exit now\r", "/QUIT\r"] {
        let output = terminal_sequence(
            command(),
            &["agents", "--trust-project-instructions"],
            &[("New task › ", input), ("Background session ", "\x1b")],
        );
        assert!(output.status.success(), "{}", text(&output).1);
        let list = command()
            .args(["agents", "--json", "--all"])
            .output()
            .unwrap();
        assert!(list.status.success(), "{}", text(&list).1);
        let sessions: Vec<Value> = serde_json::from_slice(&list.stdout).unwrap();
        for session in &sessions {
            let stopped = command()
                .args(["stop", session["sessionId"].as_str().unwrap()])
                .output()
                .unwrap();
            assert!(stopped.status.success(), "{}", text(&stopped).1);
        }
        assert!(sessions.is_empty(), "{input:?}: {sessions:?}");
    }
}
