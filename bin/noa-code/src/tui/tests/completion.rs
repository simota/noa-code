use crate::settings::DirectorySettings;
use crate::tui::command_menu::{
    FREQUENT_COMMANDS, command_description, command_names, matching_commands,
};
use crate::tui::commands::{add_dir_command, skill_command};
use crate::tui::editor::Editor;
use crate::tui::mentions::{
    EditorWorkspace, complete_file_mention, matching_file_mentions, matching_resource_mentions,
};
use crate::tui::prompt_hints::prompt_hint;
use crate::tui::prompt_keys::{PromptMode, complete_command};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use noa_code_tools::PermissionRules;

#[test]
fn completion_only_matches_a_command_at_the_end_of_a_task_draft() {
    let command_matches =
        |editor: &Editor, mode| matching_commands(editor, mode, &[], None, None, true);
    let mut editor = Editor::default();
    editor.insert("/sk");
    assert_eq!(
        command_matches(&editor, PromptMode::Task),
        ["/skill", "/skills", "/skill-doctor"]
    );
    assert!(command_matches(&editor, PromptMode::Reply).is_empty());
    assert!(command_matches(&editor, PromptMode::TaskWithoutCommands).is_empty());
    assert!(!prompt_hint(PromptMode::TaskWithoutCommands, 80).contains("/help"));
    editor.left();
    assert!(command_matches(&editor, PromptMode::Task).is_empty());
    for text in ["", "see /sk", "/skill check", "/sk\n", "/unknown"] {
        editor.replace_text(text);
        assert!(
            command_matches(&editor, PromptMode::Task).is_empty(),
            "{text}"
        );
    }
    editor.replace_text("/hand");
    assert_eq!(
        command_matches(&editor, PromptMode::ContextFull),
        ["/handoff"]
    );
    editor.replace_text("/mi");
    assert_eq!(
        matching_commands(
            &editor,
            PromptMode::Task,
            &["/migrate".into()],
            None,
            None,
            true
        ),
        ["/migrate"]
    );
}

#[test]
fn slash_menu_puts_exact_then_frequent_commands_first() {
    let mut editor = Editor::default();
    editor.insert("/");
    let all = matching_commands(&editor, PromptMode::Task, &[], None, None, true);
    assert_eq!(all[..FREQUENT_COMMANDS.len()], *FREQUENT_COMMANDS);
    assert_eq!(all.len(), command_names(&[], true).count());
    editor.replace_text("/re");
    assert_eq!(
        matching_commands(&editor, PromptMode::Task, &[], None, None, true)[..3],
        ["/resume", "/review", "/release-notes"]
    );
    editor.replace_text("/deploy");
    assert_eq!(
        matching_commands(
            &editor,
            PromptMode::Task,
            &["/deploy-all".into(), "/deploy".into()],
            None,
            None,
            true
        ),
        ["/deploy", "/deploy-all"]
    );
}

#[test]
fn every_builtin_command_has_a_one_line_description() {
    for name in command_names(&[], true) {
        let description = command_description(name);
        assert!(
            description
                .as_deref()
                .is_some_and(|text| !text.is_empty() && !text.contains('\n')),
            "{name}: {description:?}"
        );
    }
    assert_eq!(
        command_description("/help").as_deref(),
        Some("Show shortcuts and commands")
    );
    assert_eq!(
        command_description("/handoff").as_deref(),
        Some(
            "Start a fresh context with a summary of this conversation. Supply a new path to save the new session."
        )
    );
    assert_eq!(command_description("/samples:deploy-app"), None);
}

#[test]
fn setup_wizards_stay_out_of_the_menu_until_listed_or_typed_in_full() {
    let mut editor = Editor::default();
    editor.insert("/setup");
    assert!(matching_commands(&editor, PromptMode::Task, &[], None, None, true).is_empty());
    assert_eq!(
        matching_commands(
            &editor,
            PromptMode::Task,
            &["/setup-vertex".into()],
            None,
            None,
            true
        ),
        ["/setup-vertex"]
    );
    editor.replace_text("/setup-bedrock");
    assert_eq!(
        matching_commands(&editor, PromptMode::Task, &[], None, None, true),
        ["/setup-bedrock"]
    );
    assert!(!command_names(&[], true).any(|name| name.starts_with("/setup-")));
    assert_eq!(skill_command("/setup-bedrock"), None);
}

#[test]
fn shell_completion_uses_local_commands_and_ignores_ordinary_prompts() {
    let mut editor = Editor::new(vec!["! printf prompt".into()]);
    editor.remember_shell("printf local", "! printf local".into());
    editor.remember_shell("printf latest", "! printf latest".into());
    editor.remember_shell("printf-other", "! printf-other".into());
    editor.replace_text("! printf ");
    assert_eq!(
        matching_commands(&editor, PromptMode::Task, &[], None, None, true),
        ["! printf latest", "! printf local"],
    );
}

#[test]
fn shell_path_completion_uses_bash_directory_and_escapes_filenames() {
    let cwd = std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
    let shell_cwd = cwd.join("shell");
    let source = shell_cwd.join("source files");
    std::fs::create_dir_all(source.join("build dir")).unwrap();
    std::fs::write(source.join("build $(touch ran).txt"), "").unwrap();
    std::fs::write(source.join(".hidden"), "").unwrap();
    let directories = DirectorySettings::default();
    directories.change_shell_directory(&shell_cwd);
    let mut editor = Editor::default();
    editor.insert("! cat > result './source files/bu");
    let complete = |editor: &Editor| {
        matching_commands(
            editor,
            PromptMode::TaskWithoutCommands,
            &[],
            Some(&cwd),
            Some(&directories),
            true,
        )
    };
    assert_eq!(
        complete(&editor),
        [
            r"! cat > result ./source\ files/build\ \$\(touch\ ran\).txt",
            r"! cat > result ./source\ files/build\ dir/",
        ],
    );
    editor.replace_text(r"! ls ./source\ files/");
    assert_eq!(complete(&editor).len(), 2);
    editor.replace_text(r"! ls ./source\ files/.");
    assert_eq!(complete(&editor), [r"! ls ./source\ files/.hidden"]);
    std::fs::remove_dir_all(cwd).unwrap();
}

#[test]
fn mcp_resource_completion_replaces_the_mention_and_preserves_the_draft() {
    let mut editor = Editor::default();
    editor.insert("Compare the documents @docsgd");
    let resources = vec![
        "@docs:doc://guide".to_owned(),
        "@docs:doc://reference".to_owned(),
    ];
    let mut matches = matching_resource_mentions(&editor, PromptMode::Task, &resources);
    assert_eq!(matches, ["Compare the documents @docs:doc://guide"]);
    complete_command(&mut editor, &mut matches);
    assert_eq!(editor.take(), "Compare the documents @docs:doc://guide");
}

#[tokio::test(flavor = "multi_thread")]
async fn file_mentions_come_from_the_configured_command_when_one_is_set() {
    let cwd = noa_code_tools::tempdir().unwrap();
    let rules = PermissionRules::default();
    let command = crate::file_suggestion::FileSuggestion::from_config(&serde_json::json!({
        "type": "command",
        "command": "printf 'src/components/Button.tsx\\nsrc/components/Modal.tsx\\n'",
    }))
    .unwrap();
    let mut workspace = EditorWorkspace {
        cwd: cwd.path(),
        ide: None,
        permissions: Some(&rules),
        launch_roots: &[],
        respect_gitignore: true,
        external_editor_reference: None,
        file_suggestion: Some(&command),
    };
    let mut editor = Editor::default();
    editor.insert("Open @src/comp");
    assert_eq!(
        matching_file_mentions(&editor, PromptMode::Task, workspace),
        [
            "Open @src/components/Button.tsx ",
            "Open @src/components/Modal.tsx "
        ]
    );
    workspace.file_suggestion = None;
    assert!(matching_file_mentions(&editor, PromptMode::Task, workspace).is_empty());
}

#[test]
fn file_mention_completion_accepts_spaces_with_enter_and_descends_with_tab() {
    let directory = noa_code_tools::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join("design notes")).unwrap();
    std::fs::write(cwd.join("design notes/plan v2.pdf"), "").unwrap();
    let rules = PermissionRules::default();
    let workspace = EditorWorkspace {
        cwd: &cwd,
        ide: None,
        permissions: Some(&rules),
        launch_roots: &[],
        respect_gitignore: true,
        external_editor_reference: None,
        file_suggestion: None,
    };
    let mut editor = Editor::default();
    editor.insert("Compare @des");
    let paths = matching_file_mentions(&editor, PromptMode::Task, workspace);
    assert!(complete_file_mention(
        &mut editor,
        KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
        &paths,
        false
    ));
    assert_eq!(
        editor.text().iter().collect::<String>(),
        r"Compare @design\ notes/"
    );
    let paths = matching_file_mentions(&editor, PromptMode::Task, workspace);
    assert!(!complete_file_mention(
        &mut editor,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &paths,
        false
    ));
    editor.insert("pl");
    let paths = matching_file_mentions(&editor, PromptMode::Task, workspace);
    assert!(complete_file_mention(
        &mut editor,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &paths,
        false
    ));
    assert_eq!(editor.take(), r"Compare @design\ notes/plan\ v2.pdf ");
}

#[test]
fn add_dir_completes_directory_arguments_even_with_spaces() {
    let root = std::env::temp_dir().join(crate::managed_sessions::random_session_id().unwrap());
    let cwd = root.join("work");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir(root.join("shared project")).unwrap();
    std::fs::write(root.join("shared file"), "").unwrap();
    let mut editor = Editor::default();
    editor.insert("/add-dir ../shared ");
    let mut candidates = matching_commands(&editor, PromptMode::Task, &[], Some(&cwd), None, true);
    assert_eq!(candidates, ["/add-dir ../shared project"]);
    complete_command(&mut editor, &mut candidates);
    assert_eq!(
        add_dir_command(&editor.text().iter().collect::<String>()),
        Some("../shared project")
    );
    assert!(
        matching_commands(
            &editor,
            PromptMode::TaskWithoutCommands,
            &[],
            Some(&cwd),
            None,
            true,
        )
        .is_empty()
    );
    std::fs::remove_dir_all(root).unwrap();
}
