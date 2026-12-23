use crate::support::cli::noa_code_command;
use crate::support::cli::offline_command;
use crate::support::cli::text;
use crate::support::renderer_fixtures::save_focus_fixture;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::terminal_sequence;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::json;

#[test]
fn working_chat_prompt_keeps_the_edited_draft_and_reports_the_running_hook() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let session = workspace.path("working-editor.jsonl");
    save_focus_fixture(&session, &workspace);
    std::fs::write(
        state.path(".claude.json"),
        r#"{"externalEditorContext":true}"#,
    )
    .unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Chat","bindings":{
            "ctrl+k ctrl+e":"chat:externalEditor"
        }}]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path("edit.sh"),
        r#"grep -Fxq '# Latest final answer' "$1" || exit 1
test "$(tail -n 1 "$1")" = waiting-draft || exit 1
touch editor-opened
tries=0
while [ ! -f hook-finished ] && [ "$tries" -lt 250 ]; do
    sleep 0.02
    tries=$((tries + 1))
done
test -f hook-finished || exit 1
printf editor-finished-draft > "$1"
"#,
    )
    .unwrap();
    let mut command = noa_code_command(None, None);
    command
        .env("XDG_STATE_HOME", &state.0)
        .env("CLAUDE_CONFIG_DIR", &state.0)
        .env("ANTHROPIC_API_KEY", "local-fixture")
        .env("ANTHROPIC_BASE_URL", "not a URL")
        .env("TERM", "xterm")
        .env("VISUAL", "sh ./edit.sh")
        .current_dir(&workspace.0);
    let result = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "--resume",
            session.to_str().unwrap(),
            "--",
            "first prompt",
        ],
        &[
            ("Working · /btw", "waiting-draft"),
            ("waiting-draft", "\x0b\x05"),
            ("Enter send", "\x03\x03"),
        ],
        true,
    );
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    assert!(screen.contains("editor-finished-draft"), "{screen}");
    assert!(
        screen.contains("The worker completed its hook."),
        "{screen}"
    );
    assert!(!screen.contains("Model request failed"), "{screen}");
}

#[test]
fn attached_chat_prompt_recovers_the_workers_result_after_editing_its_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let id = "645844fe-d4df-4a42-8cba-5d1442eb50b6";
    let hooks = hook_completing_during_edit(&workspace);
    let transcript = state.path(&format!("noa-code/sessions/{id}/print.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    save_focus_fixture(&transcript, &workspace);
    std::fs::write(
        state.path(".claude.json"),
        r#"{"externalEditorContext":true}"#,
    )
    .unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Chat","bindings":{
            "ctrl+e":"chat:externalEditor"
        }}]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        workspace.path("edit.sh"),
        r#"grep -Fxq '# Latest final answer' "$1" || exit 1
test "$(tail -n 1 "$1")" = attached-draft || exit 1
touch editor-opened
tries=0
run=$(cat "$EDITOR_JOB/current") || exit 1
until grep -qs 'The worker completed its hook.' "$EDITOR_JOB/run-$run/output"; do
    test "$tries" -lt 250 || exit 1
    sleep 0.02
    tries=$((tries + 1))
done
printf editor-finished-attachment > "$1"
"#,
    )
    .unwrap();
    let command = || {
        let mut command = offline_command(&state, &workspace);
        command
            .env("CLAUDE_CONFIG_DIR", &state.0)
            .env("TERM", "xterm")
            .env("VISUAL", "sh ./edit.sh")
            .env(
                "EDITOR_JOB",
                state.path(&format!("noa-code/background-sessions/{id}")),
            );
        command
    };
    let started = command()
        .args([
            "--bg",
            "--trust-project-instructions",
            "--resume",
            id,
            "--model",
            "sonnet",
            "--settings",
            &hooks,
            "--",
            "first prompt",
        ])
        .output()
        .unwrap();
    assert!(started.status.success(), "{}", text(&started).1);
    let result = terminal_sequence(
        command(),
        &["attach", id],
        &[
            ("noa-code> ", "attached-draft"),
            ("noa-code> attached-draft", "\x05"),
            ("The worker completed its hook.", "\x1a"),
        ],
    );
    let stopped = command().args(["stop", id]).output().unwrap();
    assert!(stopped.status.success(), "{}", text(&stopped).1);
    let screen = text(&result).1;
    assert!(result.status.success(), "{screen}");
    assert!(
        screen.contains("noa-code> editor-finished-attachment"),
        "{screen}"
    );
    assert!(!screen.contains("Model request failed"), "{screen}");
}
