use crate::support::cli::text;
use crate::support::renderer_fixtures::selection_reply;
use crate::support::session_fixtures::hook_completing_during_edit;
use crate::support::terminal::drive_terminal;
use crate::support::terminal::terminal_prompt;
use crate::support::terminal::terminal_sequence_with_stdout;
use crate::support::workspace::Workspace;
use serde_json::{Value, json};
use std::collections::VecDeque;

#[test]
fn terminal_permissions_mouse_filters_scrolled_rules_and_opens_the_correct_confirmation() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let rules: Vec<_> = (0..42)
        .map(|index| format!("Read(./blocked-{index:02}.txt)"))
        .collect();
    let settings = state.path("settings.json");
    let original = json!({
        "env":{"CLAUDE_CODE_SCROLL_SPEED":"12"},
        "permissions":{"allow":["Read(./allowed.txt)"],"deny":rules}
    });
    std::fs::write(&settings, original.to_string()).unwrap();
    let (mut command, path) = selection_reply(&state, &workspace, "Previous answer");
    command
        .env("NOA_TEST_TERMINAL_COLUMNS", "100")
        .env_remove("CLAUDE_CODE_SCROLL_SPEED")
        .env("NO_COLOR", "1")
        .env_remove("TERMINAL_EMULATOR")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE")
        .env_remove("CLAUDE_CODE_DISABLE_MOUSE_CLICKS");
    let checked = settings.clone();
    let before = original.clone();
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
                0 => (terminal_prompt(screen, "Enter send")?, "/permissions\r"),
                1 => (
                    terminal_prompt(screen, "Recently blocked  [Allow]  Ask  Deny")?,
                    "\x1b[<0;34;2M\x1b[<0;34;2m",
                ),
                2 => (
                    terminal_prompt(screen, "Read(./blocked-00.txt)")?,
                    "\x1b[<65;20;10M",
                ),
                3 => (
                    terminal_prompt(screen, "Read(./blocked-25.txt)")?,
                    "\x1b[<35;22;10M\x1b[<0;100;22M\x1b[<0;100;22m",
                ),
                4 => (
                    terminal_prompt(screen, "Read(./blocked-41.txt)")?,
                    "\x1b[<0;11;4M\x1b[<0;11;4mblocked-37",
                ),
                5 | 7 => {
                    let filter = terminal_prompt(screen, "Search: blocked-37")?;
                    let end =
                        filter + terminal_prompt(&screen[filter..], "Read(./blocked-37.txt)")?;
                    let saved: Value =
                        serde_json::from_slice(&std::fs::read(&checked).unwrap()).unwrap();
                    assert_eq!(saved, before);
                    (end, "\x1b[<0;8;5M\x1b[<0;8;5m")
                }
                6 | 8 => {
                    let title = terminal_prompt(screen, "Delete deny rule?")?;
                    let end = title + terminal_prompt(&screen[title..], "Read(./blocked-37.txt)")?;
                    (end, if stage == 6 { "\r" } else { "\x1b[B\r" })
                }
                9 => (terminal_prompt(screen, "No matching entries")?, "\x1b"),
                10 => {
                    let ready = terminal_prompt(screen, "\x1b[?2004h")?;
                    (
                        ready + terminal_prompt(&screen[ready..], "Enter send")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Permissions · Deny"), "{screen}");
    assert!(screen.contains('█'), "{screen}");
    let saved: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
    let mut expected = original;
    expected["permissions"]["deny"]
        .as_array_mut()
        .unwrap()
        .remove(37);
    assert_eq!(saved, expected);
}

#[test]
fn terminal_permissions_tabs_show_and_filter_rules_by_behavior() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let directory = Workspace::new();
    let settings = json!({"permissions":{
        "allow":["Read(./green.txt)","Read(./red.txt)"],
        "ask":["Read(./review.txt)"],
        "deny":["Read(./blocked.txt)"],
        "additionalDirectories":[directory.0]
    }})
    .to_string();
    std::fs::write(state.path("settings.json"), &settings).unwrap();
    std::fs::write(
        state.path("keybindings.json"),
        r#"{"bindings":[{"context":"Tabs","bindings":{
            "tab":null,"right":null,"shift+tab":null,"left":null,
            "ctrl+x n":"tabs:next","ctrl+b":"tabs:previous"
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
                0 => (terminal_prompt(screen, "Enter send")?, "/permissions\r"),
                1 => (terminal_prompt(screen, "Read(./red.txt)")?, "/green\r"),
                2 => {
                    let query = terminal_prompt(screen, "Search: green")?;
                    let end =
                        query + terminal_prompt(&screen[query..], "Ctrl+B / Ctrl+X N switch tabs")?;
                    assert!(terminal_prompt(&screen[query..end], "Read(./green.txt)").is_some());
                    assert!(terminal_prompt(&screen[query..end], "Read(./red.txt)").is_none());
                    (end, "\t\x1b[C\x18n")
                }
                3 => (terminal_prompt(screen, "Read(./review.txt)")?, "\x1b[Bj"),
                4 => (terminal_prompt(screen, "› Read(./review.txt)")?, "\x18n"),
                5 => (
                    terminal_prompt(screen, "Read(./blocked.txt)")?,
                    "\x18n\x18n",
                ),
                6 => (terminal_prompt(screen, "Additional directory ·")?, "\x1b"),
                7 => {
                    let ready = terminal_prompt(screen, "\x1b[?2004h")?;
                    (
                        ready + terminal_prompt(&screen[ready..], "Enter send")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(screen.contains("Permissions · Workspace"), "{screen}");
    assert_eq!(
        std::fs::read_to_string(state.path("settings.json")).unwrap(),
        settings
    );
}

#[test]
fn terminal_permissions_adds_a_rule_to_the_selected_settings_scope() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    std::fs::write(
        state.path("settings.json"),
        r#"{"permissions":{"deny":["Read(./blocked.txt)"]}}"#,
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
                0 => (terminal_prompt(screen, "Enter send")?, "/permissions\r"),
                1 => (terminal_prompt(screen, "Add a new rule…")?, "\x1b[B"),
                2 => (terminal_prompt(screen, "› Add a new rule…")?, "\r"),
                3 => (
                    terminal_prompt(screen, "Enter reply")?,
                    "Read(./approved.txt)\r",
                ),
                4 => (terminal_prompt(screen, "Personal settings")?, "\x1b[F\r"),
                5 => (terminal_prompt(screen, "Read(./approved.txt) ·")?, "\x1b"),
                6 => {
                    let ready = terminal_prompt(screen, "\x1b[?2004h")?;
                    (
                        ready + terminal_prompt(&screen[ready..], "Enter send")?,
                        "/exit\r",
                    )
                }
                _ => return None,
            };
            stage += 1;
            Some((end, keys.into()))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    let settings: Value =
        serde_json::from_slice(&std::fs::read(state.path("settings.json")).unwrap()).unwrap();
    assert_eq!(
        settings["permissions"]["allow"],
        json!(["Read(./approved.txt)"])
    );
    assert_eq!(
        settings["permissions"]["deny"],
        json!(["Read(./blocked.txt)"])
    );
    assert!(!workspace.path(".claude/settings.json").exists());
}

#[test]
fn terminal_permissions_deletes_only_the_confirmed_rule() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let personal = state.path("settings.json");
    let project = workspace.path(".claude/settings.json");
    std::fs::create_dir(project.parent().unwrap()).unwrap();
    let original =
        json!({"permissions":{"allow":["read(*)", "Read(./retained.txt)"],"ask":["Read"]}});
    let shared = json!({"permissions":{"allow":["read(*)"]}});
    std::fs::write(&personal, original.to_string()).unwrap();
    std::fs::write(&project, shared.to_string()).unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let checked = personal.clone();
    let query = format!("/read(*) · {}\x1b[B", personal.display());
    let mut steps = [
        ("Enter send", "/permissions\r"),
        ("Permissions · Allow", query.as_str()),
        ("› read(*) ·", "\r"),
        ("Delete allow rule?", "\r"),
        ("› read(*) ·", "\r"),
        ("Delete allow rule?", "\x1b[B\r"),
        ("Permissions · Allow", "\x1b"),
        ("Enter send", "/exit\r"),
    ]
    .into_iter()
    .map(|(marker, keys)| (marker, keys.to_owned()))
    .collect::<VecDeque<_>>();
    let expected = original.clone();
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front()?;
            let end = terminal_prompt(screen, marker)?;
            if *marker == "Delete allow rule?" && keys.starts_with('\x1b') {
                let disk: Value =
                    serde_json::from_slice(&std::fs::read(&checked).unwrap()).unwrap();
                assert_eq!(disk, expected);
            }
            Some((end, steps.pop_front()?.1))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&personal).unwrap()).unwrap(),
        json!({"permissions":{"allow":["Read(./retained.txt)"],"ask":["Read"]}})
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(&project).unwrap()).unwrap(),
        shared
    );
}

#[test]
fn terminal_permissions_workspace_completes_a_directory_and_requires_approval() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let extra = state.path("shared notes");
    std::fs::create_dir(&extra).unwrap();
    let partial = state.path("shared n");
    let partial = partial.to_str().unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let mut steps = [
        ("Enter send", "/permissions\r"),
        ("Permissions · Allow", "\x1b[D\x1b[D"),
        ("Permissions · Workspace", "\x1b[B"),
        ("› Add directory…", "\r"),
        ("Enter reply", partial),
        ("shared notes", "\t"),
        ("shared notes", "\r"),
        ("Enter reply", "\x1b"),
        ("› Add directory…", "\r"),
        ("Enter reply", partial),
        ("shared notes", "\t\r"),
        ("Enter reply", "yes\r"),
        ("Additional directory ·", "\x1b"),
        ("Enter send", "/exit\r"),
    ]
    .into_iter()
    .map(|(marker, keys)| (marker, keys.to_owned()))
    .collect::<VecDeque<_>>();
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--resume",
            path.to_str().unwrap(),
        ],
        true,
        move |screen| {
            let (marker, _) = steps.front()?;
            let end = terminal_prompt(screen, marker)?;
            assert!(
                terminal_prompt(screen, "Additional directory ·").is_none()
                    || *marker == "Additional directory ·"
            );
            Some((end, steps.pop_front()?.1))
        },
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert!(
        screen.contains("Add a working directory for this session"),
        "{screen}"
    );
    assert!(screen.contains("Directory addition cancelled."), "{screen}");
    assert!(screen.contains("Added working directory:"), "{screen}");
    assert!(!workspace.path(".claude/settings.local.json").exists());
}

#[test]
fn terminal_permissions_workspace_removes_a_directory_for_the_current_session() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let removed = state.path("configured-root");
    let retained = state.path("launch-root");
    std::fs::create_dir(&removed).unwrap();
    std::fs::create_dir(&retained).unwrap();
    let settings = state.path("settings.json");
    let original = json!({"permissions":{"additionalDirectories":[removed]}});
    std::fs::write(&settings, original.to_string()).unwrap();
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let output = terminal_sequence_with_stdout(
        command,
        &[
            "--trust-project-instructions",
            "--add-dir",
            retained.to_str().unwrap(),
            "--resume",
            path.to_str().unwrap(),
        ],
        &[
            ("Enter send", "/permissions\r"),
            ("Permissions · Allow", "\x1b[D\x1b[D"),
            ("Permissions · Workspace", "/configured-root\x1b[B"),
            ("› Additional directory ·", "\r"),
            ("Remove directory from this session?", "\r"),
            ("› Additional directory ·", "\r"),
            ("Remove directory from this session?", "\x1b[B\r"),
            ("No matching entries", "/\x15launch-root\x1b[B"),
            ("› Additional directory ·", "\x1b"),
            ("Enter send", "/exit\r"),
        ],
        true,
    );
    let screen = text(&output).1;
    assert!(output.status.success(), "{screen}");
    assert_eq!(
        serde_json::from_slice::<Value>(&std::fs::read(settings).unwrap()).unwrap(),
        original
    );
    assert!(removed.is_dir());
}

#[test]
fn working_chat_permissions_tabs_return_to_the_running_turn() {
    let state = Workspace::new();
    let workspace = Workspace::new();
    let hooks = hook_completing_during_edit(&workspace);
    let release = workspace.path("editor-opened");
    let finished = workspace.path("hook-finished");
    let (command, path) = selection_reply(&state, &workspace, "Previous answer");
    let mut steps = VecDeque::from([
        ("Working · /btw", "/permissions\r"),
        ("Permissions · Allow", "\x1b[D"),
        ("Permissions · Recently blocked", "\x1b[D"),
        ("Permissions · Workspace", "\x1b"),
        ("Working · /btw", "/permissions nosuch\r"),
        ("Unknown permission mode nosuch", ""),
        ("Working · /btw", "Draft after permissions"),
        ("› Draft after permissions", ""),
        ("The worker completed its hook.", "\x03/exit\r"),
    ]);
    let output = drive_terminal(
        command,
        &[
            "--trust-project-instructions",
            "--settings",
            &hooks,
            "--resume",
            path.to_str().unwrap(),
            "Hold this turn",
        ],
        true,
        move |screen| {
            let (marker, keys) = steps.front().copied()?;
            let mut end = terminal_prompt(screen, marker)?;
            if marker == "› Draft after permissions" {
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
    assert!(!screen.contains("Queued: /permissions"), "{screen}");
    assert!(!screen.contains("› /permissions\x1b[0m\r\n"), "{screen}");
}
