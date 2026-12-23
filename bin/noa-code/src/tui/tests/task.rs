use crate::tui::editor::Editor;
use crate::tui::pending_inputs::PendingInputs;
use crate::tui::task::{REVIEW_MARKER, SKILL_MARKER, Task, visible_task};
use crate::tui::text::safe_text;
use noa_code_core::Block;
use noa_code_tools::{ContextFiles, SkillContent};

#[test]
fn skill_stacks_share_trailing_arguments_only_for_terminal_tasks() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (name, header) in [
        ("alpha", "disallowed-tools: Write\n"),
        ("beta", "disallowed-tools: Edit\n"),
        ("gamma", ""),
        ("delta", ""),
        ("epsilon", ""),
        ("zeta", ""),
        ("eta", ""),
        ("forked", "context: fork\n"),
        ("tool-only", "user-invocable: false\n"),
    ] {
        let folder = cwd.join(".claude/skills").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            format!("---\ndescription: Fixture\n{header}---\n{name} arguments: $ARGUMENTS"),
        )
        .unwrap();
    }
    let files = ContextFiles::new(cwd, &[], "skills");
    for (text, expected, arguments) in [
        (
            "/alpha /beta find two words",
            &["alpha", "beta"][..],
            "find two words",
        ),
        (
            "/alpha /beta /forked example",
            &["alpha", "beta"],
            "/forked example",
        ),
        (
            "/alpha /tool-only example",
            &["alpha"],
            "/tool-only example",
        ),
        ("/alpha /unknown /beta", &["alpha"], "/unknown /beta"),
        ("/alpha /status /beta", &["alpha"], "/status /beta"),
        (
            "/alpha /beta /gamma /delta /epsilon /zeta /eta end",
            &["alpha", "beta", "gamma", "delta", "epsilon", "zeta"],
            "/eta end",
        ),
    ] {
        let mut task = Task::from_terminal(text.into());
        task.apply_project_skill(&files).unwrap();
        task.apply_project_skill(&files).unwrap();
        assert!(task.forked_skill.is_none(), "{text}");
        let names: Vec<_> = task
            .skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect();
        assert_eq!(names, expected, "{text}");
        for skill in task.skills {
            let SkillContent::Inline { body, .. } = skill.content else {
                panic!("expected inline skill {}", skill.name);
            };
            assert_eq!(
                body.trim(),
                format!("{} arguments: {arguments}", skill.name)
            );
        }
    }

    let mut task = Task::new("/alpha /beta unstacked".into());
    task.apply_project_skill(&files).unwrap();
    assert_eq!(task.skills.len(), 1);
    assert_eq!(task.skills[0].arguments, "/beta unstacked");
    let mut first_fork = Task::from_terminal("/forked /beta example".into());
    first_fork.apply_project_skill(&files).unwrap();
    assert!(first_fork.skills.is_empty());
    assert!(
        first_fork
            .forked_skill
            .unwrap()
            .body
            .contains("/beta example")
    );
}

#[tokio::test]
async fn stacked_inline_skills_each_supply_their_turn_permissions() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    for (name, denied) in [("alpha", "Write"), ("beta", "Edit")] {
        let folder = cwd.join(".claude/skills").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            format!("---\ndescription: Fixture\ndisallowed-tools: {denied}\n---\n{name}"),
        )
        .unwrap();
    }
    let files = ContextFiles::new(cwd, &[], "skills");
    let mut task = Task::from_terminal("/alpha /beta check".into());
    task.apply_project_skill(&files).unwrap();
    noa_code_tools::with_skill_permissions(task.skill_permissions(), async {
        assert!(!noa_code_tools::skill_permits_tool("write"));
        assert!(!noa_code_tools::skill_permits_tool("edit"));
        assert!(noa_code_tools::skill_permits_tool("read"));
    })
    .await;
    assert!(noa_code_tools::skill_permits_tool("write"));
    assert!(noa_code_tools::skill_permits_tool("edit"));
}

#[test]
fn visible_task_hides_attached_skills_and_review_findings() {
    let findings = format!("{REVIEW_MARKER}[]\n</review_findings>");
    let skill = format!("{SKILL_MARKER}tdd\">\nbody\n</selected_skill>");
    assert_eq!(visible_task(&format!("fix it{findings}")), "fix it");
    assert_eq!(visible_task(&format!("fix it{skill}{findings}")), "fix it");
    assert_eq!(visible_task(&format!("fix it{findings}{skill}")), "fix it");
    assert_eq!(visible_task("plain"), "plain");
    let brief = noa_code_agent::handoff_brief(&["old".into()], &[], None);
    assert_eq!(
        visible_task(&format!("{brief}new task{findings}")),
        "new task"
    );
}

#[test]
fn external_text_cannot_emit_terminal_control_sequences() {
    assert_eq!(safe_text("\u{1b}[2J\tline\r\n"), "[2J\tline\n");
}

#[test]
fn only_a_standalone_keyword_in_a_user_prompt_requests_ultrathink() {
    for (text, expected) in [
        ("Check this, ultrathink.", true),
        ("ULTRATHINK\nCompare the options", true),
        ("Review `type ultrathink here`.", false),
        ("Example:\n```\nuse ` and ultrathink\n```", false),
        ("Search for \"the ultrathink keyword\".", false),
        ("「ultrathink」と表示される", false),
        ("確認して、ultrathink。", true),
        ("Review (example ultrathink) later.", false),
        ("Read docs/ultrathink or ultrathink.md.", false),
        ("Use ultrathink-mode.", false),
        ("/example ultrathink", false),
        ("! echo ultrathink", false),
        ("Don't forget to ultrathink.", true),
    ] {
        assert_eq!(
            Task::from_terminal(text.into()).ultrathink(),
            expected,
            "{text}"
        );
    }
    assert!(!Task::new("ultrathink".into()).ultrathink());
}

#[test]
fn ultrathink_context_keeps_the_original_user_prompt() {
    let mut task = Task::from_terminal("ultrathink and check the edge cases".into());
    task.attach_ultrathink();
    let prompt = task.prompt(None);
    assert_eq!(prompt[0], Block::Text(task.text.clone()));
    assert!(matches!(&prompt[1], Block::ModelContext(text) if text.contains("ultrathink")));
}

#[test]
fn queued_ultrathink_starts_its_own_turn_when_enabled() {
    let queue = PendingInputs::default();
    let mut editor = Editor::default();
    editor.insert("Compare the options. ultrathink");
    queue.lock().drafts.push_back(editor.take_queued());
    assert!(queue.take_message(true, true).is_none());
    assert_eq!(
        queue
            .take_message(true, false)
            .map(|draft| draft.text)
            .as_deref(),
        Some("Compare the options. ultrathink")
    );
}
