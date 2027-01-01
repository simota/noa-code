use super::teammates::{TeammateInput, teammate_input};
use super::{Composer, Input, SessionSummary};
use crate::settings::DirectorySettings;
use crate::tui::RecallLimit;
use crate::tui::editor::Editor;
use crate::tui::mentions::matching_teammate_mentions;
use crate::tui::pending_inputs::PendingInputs;
use crate::tui::prompt_keys::teammate_panel_key;
use crate::tui::task::SKILL_MARKER;
use crate::{background_tasks, sessions};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use noa_code_core::Block;
use noa_code_tools::ContextFiles;
use std::path::PathBuf;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

#[test]
fn working_messages_keep_a_diff_with_the_queued_prompt_and_restore_it_on_recall() {
    let cwd = PathBuf::from("/project");
    let mut composer = Composer::new(
        "sonnet".into(),
        "workspace-write",
        Vec::new(),
        cwd.clone(),
        ContextFiles::new(&cwd, &[], "skills"),
    );
    let diff = crate::review::PromptDiff {
        path: "changed.txt".into(),
        patch: "@@ -1 +1 @@\n-before\n+after\n".into(),
    };
    composer.diff_panel.lock().unwrap().asked = Some(diff.clone());
    assert!(composer.take_prompt_diff("/help").is_none());
    assert!(composer.take_prompt_diff("!printf shell").is_none());
    composer.editor.insert("Explain this change");
    let mut draft = composer.editor.take_queued();
    draft.diff = composer.take_prompt_diff(&draft.text);
    composer.pending_inputs.lock().drafts.push_back(draft);
    assert!(composer.pending_inputs.take_message(true, false).is_none());
    let mut recalled = composer
        .pending_inputs
        .recall(true, &mut RecallLimit::new(0));
    composer.restore_prompt_diff(&mut recalled);
    composer.editor.recall_queued(recalled);
    assert_eq!(composer.editor.take(), "Explain this change");
    let attached = composer.take_prompt_diff("Explain this change").unwrap();
    assert_eq!(attached.path, diff.path);
    assert_eq!(attached.patch, diff.patch);
    assert!(composer.take_prompt_diff("Another prompt").is_none());
}

#[test]
fn working_messages_leave_the_first_local_command_and_following_drafts_queued() {
    use noa_code_agent::Observer;

    let workspace = noa_code_tools::tempdir_in("/tmp").unwrap();
    let cwd = workspace.path().to_owned();
    let file = cwd.join("source.rs");
    std::fs::write(&file, "file text").unwrap();
    let composer = Composer::new(
        "sonnet".into(),
        "workspace-write",
        Vec::new(),
        cwd.clone(),
        ContextFiles::new(&cwd, &[], "skills"),
    );
    let mut editor = Editor::default();
    for text in ["first", "!printf local", "later"] {
        editor.insert(text);
        let mut draft = editor.take_queued();
        if text == "first" {
            draft.ide_selection = crate::ide::CarriedPrompt::from_record(&serde_json::json!({
                "text":text,"selection":{"filePath":file,"text":"the submitted selection"}
            }))
            .unwrap()
            .selection;
        }
        composer.pending_inputs.lock().drafts.push_back(draft);
    }
    let mut terminal = crate::runtime::Terminal::new(false, false, true, None);
    terminal.ide = Some(crate::ide::Session::new(
        None,
        &crate::mcp::ServerSettings::default(),
        Arc::new(noa_code_tools::PermissionRules::default()),
        noa_code_tools::PermissionMode::Full,
        |_| false,
    ));
    terminal.pending_inputs = Some((
        composer.turn_inputs().unwrap(),
        DirectorySettings::default(),
        false,
    ));
    let queued = terminal.take_queued_input(&cwd).unwrap();
    assert_eq!(queued.text, "first");
    assert_eq!(queued.context.len(), 1);
    assert!(queued.context[0].contains("the submitted selection"));
    terminal.on_queued_message(&noa_code_core::Message {
        role: noa_code_core::Role::User,
        blocks: vec![
            Block::Text(queued.text),
            Block::ModelContext(queued.context[0].clone()),
        ],
    });
    assert!(terminal.take_queued_input(&cwd).is_none());
    let queue = composer.pending_inputs.lock();
    assert_eq!(
        queue
            .drafts
            .iter()
            .map(|draft| draft.text.as_str())
            .collect::<Vec<_>>(),
        ["!printf local", "later"]
    );
    assert_eq!(queue.sent, ["first"]);
}

#[test]
fn recalling_shell_input_requires_an_empty_editor_and_no_other_queued_entries() {
    let queue = PendingInputs::default();
    let mut editor = Editor::default();
    for text in ["!printf first", "!printf second"] {
        editor.insert(text);
        queue.lock().drafts.push_back(editor.take_queued());
    }
    assert!(queue.recall(true, &mut RecallLimit::new(0)).is_empty());
    assert_eq!(
        queue.lock().drafts.pop_front().unwrap().text,
        "!printf first"
    );
    assert!(queue.recall(false, &mut RecallLimit::new(0)).is_empty());
    let recalled = queue.recall(true, &mut RecallLimit::new(0));
    assert_eq!(recalled.len(), 1);
    assert_eq!(recalled[0].text, "!printf second");
    assert!(queue.lock().drafts.is_empty());
}

#[test]
fn focused_teammate_receives_text_and_skills_and_preserves_lead_commands() {
    for (prompt, expected) in [
        ("review this", TeammateInput::Prompt),
        ("/project-review current", TeammateInput::Prompt),
        ("/tasks", TeammateInput::Lead),
        ("/permissions", TeammateInput::Lead),
        ("/clear", TeammateInput::ConfirmLead),
        ("/compact custom instructions", TeammateInput::ConfirmLead),
        ("/undo 1", TeammateInput::ConfirmLead),
        ("/model sonnet", TeammateInput::LeadModel),
        ("/fast", TeammateInput::LeadModel),
    ] {
        assert_eq!(teammate_input(prompt), expected, "{prompt}");
    }
    assert!(teammate_panel_key(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::ALT
    )));
    assert!(!teammate_panel_key(KeyEvent::new(
        KeyCode::Down,
        KeyModifiers::NONE
    )));
}

#[tokio::test]
async fn composer_delivers_to_only_the_selected_teammate_and_keeps_a_failed_draft() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let tasks = background_tasks::Tasks::default();
    let launch = |name: &str| {
        let id = crate::managed_sessions::random_session_id().unwrap();
        let output = tasks.launch_teammate(
            background_tasks::Spawn {
                id: id.clone(),
                description: name.into(),
                name: Some(name.into()),
                agent_type: "reviewer".into(),
                ancestors: vec![],
                depth: 1,
                limit: Some(2),
                transcript: None,
                skill: None,
            },
            None,
            |job| {
                Box::pin(async move {
                    job.interrupt.until(std::future::pending::<()>()).await;
                    noa_code_core::ToolOutput::ok("Stopped.")
                })
            },
        );
        assert!(!output.is_error, "{}", output.content);
        tasks.matching(&id, &[]).pop().unwrap()
    };
    let first = launch("researcher");
    let second = launch("reviewer");
    let mut composer = Composer::new(
        "fixture".into(),
        "default",
        vec![],
        cwd.to_owned(),
        ContextFiles::new(cwd, &[], "skills"),
    );
    composer.restore_draft("Draft for lead");
    composer.teammate = Some(second.clone());
    composer.send_teammate_prompt("Read the report.".into());
    assert_eq!(
        second.take_user_prompt(),
        Some(vec![Block::Text("Read the report.".into())])
    );
    assert_eq!(first.take_user_prompt(), None);
    assert_eq!(
        composer.editor.text().iter().collect::<String>(),
        "Draft for lead"
    );
    tasks.stop(&second.id).unwrap();
    composer.send_teammate_prompt("Keep this unsent draft.".into());
    assert_eq!(
        composer.teammate_editors[&second.id]
            .text()
            .iter()
            .collect::<String>(),
        "Keep this unsent draft."
    );
    assert_eq!(first.take_user_prompt(), None);
    tasks.cancel_and_wait().await;
}

#[tokio::test]
async fn lead_mentions_send_to_the_named_mailbox_and_preserve_unsent_drafts() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let root = cwd.join(".claude");
    let tasks = background_tasks::Tasks::default();
    tasks
        .configure_team(root.clone(), || {
            Ok("12345678-0000-0000-0000-000000000001".into())
        })
        .unwrap();
    let launch = |name: &str| {
        let id = crate::managed_sessions::random_session_id().unwrap();
        let result = tasks.launch_teammate(
            background_tasks::Spawn {
                id: id.clone(),
                description: name.into(),
                name: Some(name.into()),
                agent_type: "reviewer".into(),
                ancestors: Vec::new(),
                depth: 1,
                limit: Some(2),
                transcript: None,
                skill: None,
            },
            None,
            |job| {
                Box::pin(async move {
                    job.interrupt.until(std::future::pending::<()>()).await;
                    noa_code_core::ToolOutput::ok("Stopped.")
                })
            },
        );
        assert!(!result.is_error, "{}", result.content);
        tasks.matching(&id, &[]).pop().unwrap()
    };
    let reviewer = launch("reviewer");
    let researcher = launch("researcher");
    std::fs::write(cwd.join("report.md"), "fixture").unwrap();
    let mut composer = Composer::new(
        "fixture".into(),
        "default",
        Vec::new(),
        cwd.to_owned(),
        ContextFiles::new(cwd, &[], "skills"),
    );
    composer.set_background_tasks(tasks.clone());
    composer.editor.replace_text("@rev");
    assert_eq!(
        matching_teammate_mentions(&composer.editor, &tasks),
        ["@reviewer "]
    );
    composer.editor.replace_text("@reviewer First line");
    assert!(matching_teammate_mentions(&composer.editor, &tasks).is_empty());
    composer.editor.take();
    assert!(!composer.send_addressed_teammate_prompt("@report.md Summarize this file."));
    assert!(!composer.send_addressed_teammate_prompt("Compare @reviewer and @researcher."));
    assert!(!composer.send_addressed_teammate_prompt("@./reviewer Read the file."));
    assert!(composer.send_addressed_teammate_prompt("@reviewer"));
    assert_eq!(composer.editor.take(), "@reviewer");
    assert!(reviewer.take_user_prompt().is_none());

    let draft = "@reviewer First line\n  Second line";
    let inbox = root.join("teams/session-12345678/inboxes/reviewer.json");
    std::fs::create_dir_all(&inbox).unwrap();
    assert!(composer.send_addressed_teammate_prompt(draft));
    assert!(reviewer.take_user_prompt().is_none());
    assert_eq!(composer.editor.take(), draft);

    std::fs::remove_dir(&inbox).unwrap();
    assert!(composer.send_addressed_teammate_prompt(draft));
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(&inbox).unwrap()).unwrap();
    assert_eq!(disk[0]["from"], "user");
    assert_eq!(disk[0]["text"], "First line\n  Second line");
    assert_eq!(
        reviewer.take_user_prompt(),
        Some(vec![Block::Text("First line\n  Second line".into())])
    );
    assert!(researcher.take_user_prompt().is_none());
    assert!(!composer.viewing_teammate());
    assert!(composer.editor.text().is_empty());
    composer.teammate = Some(researcher.clone());
    assert!(!composer.send_addressed_teammate_prompt("@reviewer Part of the current message."));
    assert!(reviewer.take_user_prompt().is_none());
    composer.teammate = None;

    tasks.stop(&reviewer.id).unwrap();
    tasks.cancel_and_wait().await;
    composer.editor.replace_text("@rev");
    assert!(matching_teammate_mentions(&composer.editor, &tasks).is_empty());
    assert!(composer.send_addressed_teammate_prompt("@reviewer Retry this."));
    assert_eq!(composer.editor.take(), "@reviewer Retry this.");
    tasks.close_team();
}

#[test]
fn compact_session_keeps_access_visible_and_status_recovers_full_values() {
    let cwd = PathBuf::from("/project/日本語の長い作業ディレクトリ名");
    let model = "anthropic / a-model-name-that-exceeds-the-pane";
    let composer = Composer::new(
        model.into(),
        "workspace-write",
        Vec::new(),
        cwd.clone(),
        ContextFiles::new(&cwd, &[], "skills"),
    );
    let summary = SessionSummary::new(&sessions::ConversationState::new(None), true);
    let mut screen = Vec::new();
    composer
        .session_summary(&mut screen, 39, &summary, false, None)
        .unwrap();
    let overview = String::from_utf8(screen).unwrap();
    assert!(overview.contains("workspace-write"));
    assert!(overview.contains("…"));
    assert!(overview.lines().skip(1).all(|line| line.width() <= 39));

    let mut screen = Vec::new();
    composer
        .session_summary(&mut screen, 39, &summary, true, None)
        .unwrap();
    let status = String::from_utf8(screen).unwrap();
    assert!(status.contains(cwd.to_str().unwrap()));
    assert!(status.contains(model));
    assert!(status.contains("In memory · /save <path>"));
}

#[test]
fn hiding_the_working_directory_removes_it_from_the_startup_logo_only() {
    let cwd = PathBuf::from("/home/someone/secret-project");
    let mut composer = Composer::new(
        "model".into(),
        "workspace-write",
        Vec::new(),
        cwd.clone(),
        ContextFiles::new(&cwd, &[], "skills"),
    );
    composer.hide_workspace = true;
    let summary = SessionSummary::new(&sessions::ConversationState::new(None), true);
    let mut screen = Vec::new();
    composer
        .session_summary(&mut screen, 80, &summary, false, None)
        .unwrap();
    let logo = String::from_utf8(screen).unwrap();
    assert!(!logo.contains("secret-project"), "{logo}");
    assert!(!logo.contains("Workspace"), "{logo}");
    let mut screen = Vec::new();
    composer
        .session_summary(&mut screen, 80, &summary, true, None)
        .unwrap();
    assert!(
        String::from_utf8(screen)
            .unwrap()
            .contains("secret-project")
    );
}

#[test]
fn skill_load_failure_preserves_draft_and_selection_for_retry() {
    let cwd = std::env::temp_dir().join(format!("noa-code-skill-recovery-{}", std::process::id()));
    std::fs::create_dir(&cwd).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    let directory = cwd.join("skills/check");
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("SKILL.md");
    let body = "Use the selected skill.";
    std::fs::write(&path, body).unwrap();
    let skills = ContextFiles::new(&cwd, &[], "skills");
    let mut composer = Composer::new(String::new(), "read-only", Vec::new(), cwd.clone(), skills);
    composer.selected_skill = Some("check".into());
    std::fs::remove_file(&path).unwrap();

    let task = "日本語の依頼\nKeep this draft.";
    let failed = composer.prepare_task(task.into());
    let selection_after_failure = composer.selected_skill.clone();
    let draft = composer.editor.take();
    std::fs::write(&path, body).unwrap();
    let retried = composer.prepare_task(draft.clone());
    let selection_after_success = composer.selected_skill.clone();
    let next = composer.prepare_task("Next prompt".into());
    std::fs::remove_dir_all(&cwd).unwrap();

    assert!(failed.is_none());
    assert_eq!(draft, task);
    assert_eq!(selection_after_failure.as_deref(), Some("check"));
    let Some(Input::Task(prepared)) = retried else {
        panic!("restored skill must prepare the task");
    };
    assert_eq!(prepared.text, task);
    assert_eq!(
        prepared.prompt(None),
        vec![Block::Text(format!(
            "{task}{SKILL_MARKER}check\">\n{body}\n</selected_skill>"
        ))]
    );
    assert!(selection_after_success.is_none());
    assert!(
        matches!(next, Some(Input::Task(task)) if task.text == "Next prompt" && task.skills.is_empty())
    );
}

#[test]
fn a_resumed_banner_recalls_the_last_request_and_reply_but_status_does_not() {
    let cwd = PathBuf::from("/project");
    let composer = Composer::new(
        "anthropic / model".into(),
        "workspace-write",
        Vec::new(),
        cwd.clone(),
        ContextFiles::new(&cwd, &[], "skills"),
    );
    let reply = "## Summary\n\nThe workspace has **three crates**:\n\n- `core` types\n\
        - tools\n\n```rust\nfn main() {}\n```\n\n1. First step with a long sentence that keeps \
        going well past the three rows that the banner allows for the reply excerpt.";
    let summary = SessionSummary {
        name: None,
        has_history: true,
        last_turn: "completed".into(),
        path: None,
        last_exchange: Some((
            "Explain   the crates\nand their roles".into(),
            Some(reply.into()),
        )),
    };
    let mut screen = Vec::new();
    composer
        .session_summary(&mut screen, 40, &summary, false, None)
        .unwrap();
    let banner = crate::tui::text::strip_terminal_escapes(&String::from_utf8(screen).unwrap());
    let lines: Vec<_> = banner.lines().collect();
    let task = lines
        .iter()
        .position(|line| line.starts_with("You  "))
        .expect(&banner);
    assert_eq!(lines[task], "You  Explain the crates and their roles");
    assert_eq!(lines[task + 1], "● Summary · The workspace has three");
    assert_eq!(lines[task + 2], "  crates: · core types · tools · First");
    assert!(lines[task + 3].starts_with("  ") && lines[task + 3].ends_with('…'));
    assert_eq!(lines[task + 4], "Ctrl+O shows the full conversation");
    assert!(lines.iter().all(|line| line.width() <= 40), "{banner}");
    assert!(!banner.contains("fn main"), "{banner}");

    let mut status = Vec::new();
    composer
        .session_summary(&mut status, 80, &summary, true, None)
        .unwrap();
    let status = String::from_utf8(status).unwrap();
    assert!(
        !status.contains("You  ") && !status.contains("Ctrl+O"),
        "{status}"
    );
}

#[test]
fn wide_status_aligns_every_value_and_names_the_recording_file() {
    let cwd = PathBuf::from("/project");
    let composer = Composer::new(
        "anthropic / model".into(),
        "workspace-write",
        Vec::new(),
        cwd.clone(),
        ContextFiles::new(&cwd, &[], "skills"),
    );
    let summary = SessionSummary {
        name: None,
        has_history: false,
        last_turn: "None yet".into(),
        path: Some(PathBuf::from("/project/notes/session.jsonl")),
        last_exchange: None,
    };
    let mut screen = Vec::new();
    composer
        .session_summary(&mut screen, 80, &summary, true, None)
        .unwrap();
    let status = String::from_utf8(screen).unwrap();
    assert!(status.starts_with('\n'), "{status:?}");
    let columns: Vec<_> = status
        .lines()
        .skip(2)
        .filter_map(|line| {
            line.find("  ")
                .map(|gap| line[gap..].find(|c| c != ' ').unwrap() + gap)
        })
        .collect();
    assert!(columns.iter().all(|&column| column == 14), "{status}");
    assert!(
        status.contains("Saving        Recording to file"),
        "{status}"
    );
    assert!(
        status.contains("File          /project/notes/session.jsonl"),
        "{status}"
    );
}
