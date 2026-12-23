use crate::support::cli::text;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::terminal::without_sgr;
use crate::support::workspace::Workspace;
use serde_json::json;
use std::collections::VecDeque;

#[test]
fn terminal_autocomplete_keybindings_apply_only_with_suggestions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Autocomplete","bindings":{
            "tab":null, "up":null, "down":null, "escape":null,
            "ctrl+x ctrl+y":"autocomplete:accept",
            "ctrl+q":"autocomplete:dismiss",
            "ctrl+b":"autocomplete:previous",
            "ctrl+f":"autocomplete:next"
        }}]})
        .to_string(),
    )
    .unwrap();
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
            ("Enter send", "/sta"),
            (
                "Ctrl+X Ctrl+Y/Enter complete · Ctrl+B/Ctrl+F choose · Ctrl+Q close",
                "\t\x1b[B\x06",
            ),
            ("\x1b[7m/statusline ", "\x02"),
            ("\x1b[7m/status ", "\x11"),
            ("Enter send", "\x1b[C\t\x18\x19\x7fa"),
            ("Ctrl+X Ctrl+Y/Enter complete", "\x06\x18\x19"),
            ("Enter run", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let screen = without_sgr(&screen);
    let drafts: Vec<_> = screen.match_indices("› /status").collect();
    assert!(!drafts.is_empty(), "{screen}");
    assert!(
        drafts
            .iter()
            .all(|(index, _)| screen[*index..].starts_with("› /statusline")
                || screen[*index..].starts_with("› /status ")),
        "{screen}"
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn terminal_autocomplete_keybindings_dismiss_before_vim_leaves_insert() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(state.path("settings.json"), r#"{"editorMode":"vim"}"#).unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "Vim INSERT")?, "/sta"),
                1 => (
                    terminal_prompt(screen, "Tab/Enter complete · ↑↓ choose · Esc close")?,
                    "\x1b",
                ),
                2 => {
                    let end = terminal_prompt(screen, "Enter send")?;
                    assert!(terminal_prompt(&screen[..end], "Vim INSERT").is_some());
                    assert!(terminal_prompt(&screen[..end], "Vim NORMAL").is_none());
                    (end, "\x1b")
                }
                3 => (terminal_prompt(screen, "Vim NORMAL")?, "\x03i/exit\r"),
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
}

#[test]
fn terminal_autocomplete_stays_available_when_unbound_escape_enters_vim_normal() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(state.path("settings.json"), r#"{"editorMode":"vim"}"#).unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Autocomplete","bindings":{
            "escape":null,"tab":null,"ctrl+n":"autocomplete:next","x":"autocomplete:accept"
        }}]}"#,
    )
    .unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let mut stage = 0;
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (end, keys) = match stage {
                0 => (terminal_prompt(screen, "Vim INSERT")?, "/sta"),
                1 => (
                    terminal_prompt(screen, "X/Enter complete · ↑↓ choose")?,
                    "\x1b",
                ),
                2 => {
                    let normal = terminal_prompt(screen, "Vim NORMAL")?;
                    (
                        normal + terminal_prompt(&screen[normal..], "X/Enter complete")?,
                        "h\x0e",
                    )
                }
                3 => (terminal_prompt(screen, "\x1b[7m/statusline ")?, "x"),
                4 => {
                    let draft = terminal_prompt(screen, "› /statusline")?;
                    (
                        draft + terminal_prompt(&screen[draft..], "Enter send")?,
                        "\x03\x04\x04",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    assert!(output.status.success(), "{}", text(&output).1);
}

#[test]
fn working_chat_autocomplete_keybindings_dismiss_and_reopen_file_suggestions() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    for name in ["notes-a.txt", "notes-z.txt"] {
        std::fs::write(workspace.path(name), name).unwrap();
    }
    std::fs::write(
        state.path("keybindings.json"),
        json!({"bindings":[{"context":"Autocomplete","bindings":{
            "tab":null, "escape":null,
            "ctrl+y":"autocomplete:accept",
            "ctrl+q":"autocomplete:dismiss",
            "ctrl+b":"autocomplete:previous"
        }}]})
        .to_string(),
    )
    .unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let complete = "› Review @notes-z.txt ";
    let mut steps = VecDeque::from([
        ("Working · /btw", "Review @not"),
        ("Ctrl+Y: @notes-a.txt   @notes-z.txt", "\t\x02"),
        ("Ctrl+Y: @notes-z.txt   @notes-a.txt", "\x11"),
        ("Working · /btw", "\x1b[C\t\x19\x7ft"),
        ("Ctrl+Y: @notes-a.txt   @notes-z.txt", "\x02\x19"),
        (complete, ""),
        ("The worker completed its hook.", "\x03\x04\x04"),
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
            if marker == complete {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            } else if marker == "The worker completed its hook." {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("› Review @notes-a.txt "), "{screen}");
    assert!(!screen.contains("Queued: Review"), "{screen}");
}

#[test]
fn terminal_renderer_completes_commands_inside_a_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let plugin = workspace.path("local-plugin");
    std::fs::create_dir_all(plugin.join(".claude-plugin")).unwrap();
    std::fs::create_dir_all(plugin.join("skills/deploy-app")).unwrap();
    std::fs::write(
        plugin.join(".claude-plugin/plugin.json"),
        r#"{"name":"samples"}"#,
    )
    .unwrap();
    std::fs::write(
        plugin.join("skills/deploy-app/SKILL.md"),
        "Draft a deployment plan.",
    )
    .unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let before = std::fs::read(&path).unwrap();
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
            "--plugin-dir",
            plugin.to_str().unwrap(),
        ],
        &[
            (
                "Enter send",
                "確認 /sta suffix\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D",
            ),
            ("Tab: /status  /statusline  /stats", "\x1b[B\x1b[B"),
            ("Tab: \x1b[7m/statusline\x1b[27m", "\r"),
            ("› 確認 /statusline suffix", "\x03Check /sta"),
            (
                "Tab: /status  /statusline  /stats",
                "\x1b[<0;29;24M\x1b[<0;29;24m",
            ),
            ("› Check /stats", "\x03Check /tmp/notes.md"),
            ("› Check /tmp/notes.md", "\x03Check /com\t"),
            ("› Check /compact", "\x03Review /deploy"),
            ("Tab: /samples:deploy-app", "\t"),
            ("› Review /samples:deploy-app", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn terminal_mcp_completions_update_while_the_draft_is_idle() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let server = workspace.path("completion-mcp.sh");
    std::fs::write(&server, r#"
{
    while [ ! -f prompts-ready ]; do sleep 0.02; done
    printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/prompts/list_changed"}'
    while [ ! -f resources-ready ]; do sleep 0.02; done
    printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/resources/list_changed"}'
} &
while IFS= read -r request; do
    id=$(printf '%s\n' "$request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    [ -n "$id" ] || continue
    case "$request" in
        *'"method":"initialize"'*)
            result='{"protocolVersion":"2024-11-05","capabilities":{"prompts":{"listChanged":true},"resources":{"listChanged":true}}}' ;;
        *'"method":"prompts/list"'*)
            if [ -f prompts-ready ]; then
                result='{"prompts":[{"name":"later"}]}'
            else
                result='{"prompts":[{"name":"earlier"}]}'
            fi ;;
        *'"method":"resources/list"'*)
            if [ -f resources-ready ]; then
                result='{"resources":[{"uri":"fixture://later","name":"Later"}]}'
            else
                result='{"resources":[{"uri":"fixture://earlier","name":"Earlier"}]}'
            fi ;;
        *) result='{}' ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#).unwrap();
    let config = json!({"fixture":{"command":"sh","args":[server]}}).to_string();
    let (command, session) = selection_reply(&state, &workspace, "Previous answer");
    let prompts_ready = workspace.path("prompts-ready");
    let resources_ready = workspace.path("resources-ready");
    let mut steps = VecDeque::from([
        ("Enter send", "/fixture:"),
        ("/fixture:earlier", ""),
        ("/fixture:later", "\x03@fixture:"),
        ("@fixture:fixture://earlier", ""),
        ("@fixture:fixture://later", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            session.to_str().unwrap(),
            "--mcp-config",
            &config,
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let end = terminal_prompt(screen, marker)?;
            if marker == "/fixture:earlier" {
                std::fs::write(&prompts_ready, "").unwrap();
            } else if marker == "@fixture:fixture://earlier" {
                std::fs::write(&resources_ready, "").unwrap();
            }
            steps.pop_front();
            Some((end, keys.to_owned()))
        },
    );
    let (_, screen) = text(&output);
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("@fixture:fixture://later"), "{screen}");
}

#[test]
fn classic_renderer_completes_commands_inside_a_draft() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let (mut command, path) = selection_reply(&state, &workspace, "Previous answer");
    command.env_remove("CLAUDE_CODE_NO_FLICKER");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "Review /com"),
            ("pact", "\t"),
            ("› Review /compact", "\x03Review /sta"),
            ("atus +2", "\t"),
            ("Tab: /status  /statusline  /stats", "\x1b[B\x1b[B\r"),
            ("› Review /statusline", "\x03Review /\t"),
            ("Tab: /help", "\x1b[B\x1b[B\r"),
            ("› Review /focus", "\x03/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(!screen.contains("Fullscreen · PgUp"), "{screen}");
}

#[test]
fn working_chat_completes_mid_prompt_commands_and_queues_unselected_text() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let mut steps = VecDeque::from([
        ("Working · /btw", "Check /com"),
        ("Tab: /compact", "\t"),
        ("› Check /compact", "\r"),
        ("Queued: Check /compact", "Then /sta"),
        ("Tab: /status  /statusline  /stats", "\r"),
        ("Queued: Then /sta", ""),
        ("Original prompt: Then /sta", "\x04\x04"),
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
            if marker == "Queued: Then /sta" {
                assert!(!finished.exists());
                std::fs::write(&release, "").unwrap();
            } else if marker == "Original prompt: Then /sta" {
                end += terminal_prompt(&screen[end..], "Enter send")?;
            }
            steps.pop_front();
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Original prompt: Check /compact"),
        "{screen}"
    );
    assert!(screen.contains("Original prompt: Then /sta"), "{screen}");
}
