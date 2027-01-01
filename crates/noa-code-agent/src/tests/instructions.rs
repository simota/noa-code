use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use noa_code_core::instruction_markdown::{
    ExternalInstructions, InstructionAttachment, InstructionLoad, InstructionMemory,
    InstructionReason, USER_INSTRUCTION_SUFFIX,
};
use noa_code_core::{
    Block, Provider, Response, StopReason, Tool, ToolContext, ToolOutput, ToolSpec,
};
use serde_json::Value;
use serde_json::json;

use super::support::{Echo, Log, agent, call};
use crate::instructions::INSTRUCTION_BYTES;
use crate::*;

fn system_prompt_with_user(config_dir: &Path, prompt: String) -> io::Result<String> {
    system_prompt_with_user_filter(config_dir, prompt, &|_| true)
}

fn system_prompt_with_user_filter(
    config_dir: &Path,
    prompt: String,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    user_instructions(config_dir, prompt, permits).map(|loaded| loaded.text)
}

fn system_prompt_with<'a>(
    cwd: &Path,
    files: impl IntoIterator<Item = &'a str>,
) -> io::Result<String> {
    system_prompt_with_base_imports(
        cwd,
        HARNESS_PROMPT.to_owned(),
        files,
        &|_| true,
        ExternalInstructions::Blocked,
    )
    .map(|loaded| loaded.text)
}

fn system_prompt_with_workspace(cwd: &Path, prompt: String) -> io::Result<String> {
    system_prompt_with_workspace_sources(cwd, prompt, InstructionSources::ALL)
}

fn system_prompt_with_workspace_sources(
    cwd: &Path,
    prompt: String,
    sources: InstructionSources,
) -> io::Result<String> {
    system_prompt_with_workspace_filter(cwd, prompt, sources, &|_| true)
}

fn system_prompt_with_workspace_filter(
    cwd: &Path,
    prompt: String,
    sources: InstructionSources,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    system_prompt_with_workspace_imports(
        cwd,
        prompt,
        sources,
        permits,
        ExternalInstructions::Blocked,
    )
    .map(|loaded| loaded.text)
}

fn additional_directory_instructions(
    directories: &[PathBuf],
    sources: InstructionSources,
    permits: &dyn Fn(&Path) -> bool,
) -> io::Result<String> {
    additional_directory_instruction_imports(
        directories,
        sources,
        permits,
        ExternalInstructions::Blocked,
    )
    .map(|loaded| loaded.text)
}

#[tokio::test]
async fn matching_file_instructions_are_sent_once_per_context_with_tool_results() {
    struct FileReader;

    #[async_trait]
    impl Tool for FileReader {
        fn spec(&self) -> ToolSpec {
            Echo.spec()
        }

        async fn run(&self, _: Value, _: &ToolContext) -> ToolOutput {
            ToolOutput::ok("file contents")
        }

        async fn run_with_file_access(
            &self,
            input: Value,
            cx: &ToolContext,
        ) -> (ToolOutput, Option<PathBuf>) {
            (self.run(input, cx).await, Some(cx.cwd.join("src/lib.rs")))
        }
    }

    let mut agent = agent(vec![
        Response {
            blocks: vec![call("first", "echo", json!({}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![call("second", "echo", json!({}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![
                Block::Opaque {
                    provider: Provider::Anthropic,
                    raw: json!({"type":"compaction","content":"Earlier reads summarized."}),
                },
                call("third", "echo", json!({})),
            ],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![call("fourth", "echo", json!({}))],
            stop: StopReason::ToolUse,
            cached_input_tokens: None,
        },
        Response {
            blocks: vec![Block::Text("done".into())],
            stop: StopReason::EndTurn,
            cached_input_tokens: None,
        },
    ]);
    agent.tools = vec![Box::new(FileReader)];
    let rule = "\n\n<path_instructions file=\"rules.md\">\nuse a fixture\n</path_instructions>";
    let from_mention = "\n\n<path_instructions file=\"src/CLAUDE.md\">\nGuide already attached by @mention\n</path_instructions>";
    let delivered = Arc::new(Mutex::new(Vec::new()));
    let observer: Arc<InstructionObserver> = {
        let delivered = delivered.clone();
        Arc::new(move |event| delivered.lock().unwrap().push(event))
    };
    agent.file_instructions = Some(Arc::new(move |path| {
        assert_eq!(path, Path::new("/w/src/lib.rs"));
        [("/w/rules.md", rule), ("/w/src/CLAUDE.md", from_mention)]
            .map(|(file, text)| {
                FileInstruction::observe(
                    InstructionAttachment {
                        text: text.to_owned(),
                        load: InstructionLoad {
                            file: file.into(),
                            memory: InstructionMemory::Project,
                            reason: InstructionReason::NestedTraversal,
                            trigger: Some(path.to_owned()),
                        },
                    },
                    observer.clone(),
                )
            })
            .into()
    }));
    let outcome = agent
        .turn()
        .run_from_blocks(
            Some(vec![
                Block::Text("check the file".into()),
                Block::ModelContext(from_mention.into()),
            ]),
            vec![],
            None,
            &mut Log::default(),
            None,
        )
        .await
        .unwrap();
    let events = delivered.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event.file.as_path())
            .collect::<Vec<_>>(),
        [
            Path::new("/w/rules.md"),
            Path::new("/w/rules.md"),
            Path::new("/w/src/CLAUDE.md")
        ]
    );
    assert!(
        events
            .iter()
            .all(|event| event.trigger.as_deref() == Some(Path::new("/w/src/lib.rs")))
    );
    let results = outcome
        .messages
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(|block| match block {
            Block::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        results,
        [
            format!("file contents{rule}").as_str(),
            "file contents",
            format!("file contents{rule}{from_mention}").as_str(),
            "file contents",
        ]
    );
}

#[test]
fn reloading_instructions_preserves_the_surrounding_custom_system_prompt() {
    let system = concat!(
        "Custom base",
        "\n\n<user_instructions file=\"CLAUDE.md\">\nold user\n</user_instructions>",
        "\n\n<project_instructions file=\"CLAUDE.md\">\nold project\n</project_instructions>",
        "\n\nCustom appendix",
    );
    let update = SystemPromptUpdate {
        range: SystemPromptUpdate::saved_instruction_range(system),
        primary: Some("\n\nnew instructions".into()),
        additional: "\n\nadditional context".into(),
        auto_memory: "\n\na remembered preference".into(),
        ..SystemPromptUpdate::default()
    };
    let prompt = update.apply(system);
    let (fixed, dynamic) =
        noa_code_core::instruction_markdown::split_system_prompt(&prompt).unwrap();
    assert_eq!(
        fixed,
        "Custom base\n\nnew instructions\n\nadditional context\n\nCustom appendix"
    );
    assert_eq!(dynamic, "a remembered preference");
}

#[test]
fn additional_directory_instructions_load_global_rules_with_the_selected_sources() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".claude/rules/nested")).unwrap();
    for (name, text) in [
        ("CLAUDE.md", "extra project"),
        ("AGENTS.md", "legacy guide"),
        ("CLAUDE.local.md", "local notes"),
        (".claude/CLAUDE.md", "extra project configuration"),
        (".claude/rules/nested/general.md", "global rules"),
        (
            ".claude/rules/scoped.md",
            "---\npaths: [src/**]\n---\nscoped rules",
        ),
        (".claude/rules/denied.md", "denied rule"),
    ] {
        std::fs::write(root.join(name), text).unwrap();
    }
    let text = additional_directory_instructions(
        std::slice::from_ref(&root),
        InstructionSources {
            project: true,
            ..InstructionSources::default()
        },
        &|path| !path.ends_with("denied.md"),
    )
    .unwrap();
    assert!(text.contains(&format!("{}/CLAUDE.md", root.display())));
    assert!(text.contains("extra project configuration"));
    assert!(text.contains("global rules"));
    for omitted in ["scoped rules", "legacy guide", "local notes", "denied rule"] {
        assert!(!text.contains(omitted), "{omitted}");
    }
}

#[test]
fn system_prompt_includes_project_instruction_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("AGENTS.md"), "use scripts/verify.sh").unwrap();
    assert!(!system_prompt(dir.path()).contains("use scripts/verify.sh"));
    let prompt = system_prompt_with(dir.path(), INSTRUCTION_FILES).unwrap();
    assert!(prompt.contains("<project_instructions file=\"AGENTS.md\">\nuse scripts/verify.sh"));
    assert!(!prompt.contains("CLAUDE.md"));
}

#[test]
fn personal_instructions_use_the_config_directory_and_allow_a_linked_file() {
    let temp = tempfile::tempdir().unwrap();
    let config = temp.path().join("config");
    let load = || system_prompt_with_user(&config, "base".into());
    assert_eq!(load().unwrap(), "base");
    std::fs::create_dir(&config).unwrap();
    let dotfile = temp.path().join("dotfile.md");
    std::fs::write(&dotfile, "Personal conventions.").unwrap();
    std::os::unix::fs::symlink(&dotfile, config.join("CLAUDE.md")).unwrap();

    let prompt = load().unwrap();
    assert_eq!(
        prompt,
        "base\n\n<user_instructions file=\"CLAUDE.md\">\nPersonal conventions.\n</user_instructions>"
    );
    assert!(validate_saved_instructions(&prompt).is_ok());
    assert!(
        validate_saved_instructions(prompt.strip_suffix(USER_INSTRUCTION_SUFFIX).unwrap()).is_err()
    );
    std::fs::write(&dotfile, vec![b'a'; INSTRUCTION_BYTES + 1]).unwrap();
    assert!(
        load()
            .unwrap_err()
            .to_string()
            .contains("user instructions exceed 128 KiB")
    );
}

#[test]
fn workspace_guides_load_in_ancestor_order_with_native_files_taking_precedence() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("repo");
    let cwd = root.join("app/services");
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::create_dir(root.join(".claude")).unwrap();
    std::fs::write(root.join(".git"), "gitdir: worktrees/repo").unwrap();
    std::fs::write(outer.path().join("CLAUDE.md"), "outside git root").unwrap();
    std::fs::write(root.join("AGENTS.md"), "fallback guide").unwrap();
    for (file, guide) in [
        ("CLAUDE.md", "root guide"),
        (".claude/CLAUDE.md", "project config guide"),
        ("CLAUDE.local.md", "root personal guide"),
        ("app/CLAUDE.md", "app guide"),
        ("app/services/CLAUDE.local.md", "service personal guide"),
    ] {
        std::fs::write(root.join(file), guide).unwrap();
    }

    let prompt = system_prompt_with_workspace(&cwd, "base".into()).unwrap();
    let files = [
        "CLAUDE.md",
        ".claude/CLAUDE.md",
        "CLAUDE.local.md",
        "app/CLAUDE.md",
        "app/services/CLAUDE.local.md",
    ];
    let order = files.map(|file| prompt.find(&format!("file=\"{file}\"")).unwrap());
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(!prompt.contains("fallback guide"));
    assert!(!prompt.contains("outside git root"));
    assert!(validate_saved_instructions(&prompt).is_ok());
}

#[test]
fn workspace_guide_sources_keep_project_and_local_notes_independent() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join(".claude")).unwrap();
    for (path, body) in [
        ("CLAUDE.md", "Shared guide"),
        (".claude/CLAUDE.md", "Second shared guide"),
        ("CLAUDE.local.md", "Local guide"),
    ] {
        std::fs::write(root.path().join(path), body).unwrap();
    }
    let load = |sources| {
        system_prompt_with_workspace_sources(root.path(), "Instructions".into(), sources).unwrap()
    };
    let project = InstructionSources {
        project: true,
        ..InstructionSources::default()
    };
    let shared = load(project);
    assert!(shared.contains("Shared guide") && shared.contains("Second shared guide"));
    assert!(!shared.contains("Local guide"));
    assert_eq!(InstructionSources::saved(&shared), project);

    let local = InstructionSources {
        local: true,
        ..InstructionSources::default()
    };
    let notes = load(local);
    assert!(notes.contains("Local guide") && !notes.contains("Shared guide"));
    assert_eq!(InstructionSources::saved(&notes), local);
    assert!(!project.includes(InstructionSources::saved(&notes)));
    assert_eq!(load(InstructionSources::default()), "Instructions");

    std::fs::remove_file(root.path().join("CLAUDE.md")).unwrap();
    std::fs::remove_file(root.path().join(".claude/CLAUDE.md")).unwrap();
    std::fs::write(root.path().join("AGENTS.md"), "Fallback guide").unwrap();
    assert_eq!(load(project), "Instructions");
    std::fs::remove_file(root.path().join("CLAUDE.local.md")).unwrap();
    assert!(load(project).contains("Fallback guide"));
}

#[test]
fn automatically_loaded_agents_files_are_not_instruction_events() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("AGENTS.md"), "Fallback guide. @details.md").unwrap();
    std::fs::write(root.path().join("details.md"), "Imported details.").unwrap();
    let loaded = system_prompt_with_workspace_imports(
        root.path(),
        "base".into(),
        InstructionSources::ALL,
        &|_| true,
        ExternalInstructions::Blocked,
    )
    .unwrap();
    assert!(loaded.text.contains("Fallback guide."));
    assert!(loaded.text.contains("Imported details."));
    assert_eq!(loaded.events.len(), 1);
    let root = root.path().canonicalize().unwrap();
    assert_eq!(loaded.events[0].file, root.join("details.md"));
    assert_eq!(
        loaded.events[0].reason,
        InstructionReason::Include(root.join("AGENTS.md"))
    );
}

#[test]
fn startup_loads_unscoped_rules_in_source_order_and_approves_shared_links() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path().canonicalize().unwrap();
    let repo = fixture.join("project");
    let personal = fixture.join("personal");
    std::fs::create_dir_all(repo.join(".claude/rules/reviews")).unwrap();
    std::fs::create_dir_all(repo.join("nested/.claude/rules")).unwrap();
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::create_dir_all(personal.join("rules")).unwrap();
    std::fs::create_dir_all(fixture.join("shared")).unwrap();
    for (name, body) in [
        ("personal/CLAUDE.md", "Personal guide body."),
        ("personal/rules/z.md", "Personal rule body."),
        ("project/CLAUDE.md", "Root guide body."),
        ("project/.claude/CLAUDE.md", "Configuration guide body."),
        (
            "project/.claude/rules/reviews/unconditional.md",
            "---\ndescription: metadata only\npaths: []\n---\nUnconditional rule body. @../../../include.md",
        ),
        (
            "project/.claude/rules/reviews/scoped.md",
            "---\npaths: ['*.rs']\n---\nScoped rule body.",
        ),
        ("project/include.md", "Imported rule notes."),
        ("project/CLAUDE.local.md", "Local guide body."),
        ("project/nested/.claude/rules/lazy.md", "Lazy rule body."),
        ("shared/project.md", "Approved shared rule."),
        (
            "shared/scoped.md",
            "---\npaths: '*.rs'\n---\nOutside scoped rule.",
        ),
        ("personal-shared.md", "Linked personal rule."),
    ] {
        std::fs::write(fixture.join(name), body).unwrap();
    }
    for (target, link) in [
        (fixture.join("shared"), repo.join(".claude/rules/linked")),
        (
            repo.join(".claude/rules"),
            repo.join(".claude/rules/reviews/loop"),
        ),
        (
            fixture.join("personal-shared.md"),
            personal.join("rules/linked.md"),
        ),
        (
            PathBuf::from("/Network/synthetic/rules"),
            repo.join(".claude/rules/network"),
        ),
    ] {
        std::os::unix::fs::symlink(target, link).unwrap();
    }
    let render = |external| {
        let prompt = system_prompt_with_user(&personal, "base".into()).unwrap();
        system_prompt_with_workspace_imports(
            &repo,
            prompt,
            InstructionSources::ALL,
            &|_| true,
            external,
        )
        .unwrap()
        .text
    };
    let candidates = std::cell::RefCell::new(Vec::new());
    let discover = |path: &Path| candidates.borrow_mut().push(path.to_owned());
    let blocked = render(ExternalInstructions::Discover(&discover));
    assert_eq!(*candidates.borrow(), [fixture.join("shared/project.md")]);
    assert!(!blocked.contains("Approved shared rule."));
    let approved = render(ExternalInstructions::Approved);
    let order = [
        "Personal guide body.",
        "Personal rule body.",
        "Root guide body.",
        "Configuration guide body.",
        "Unconditional rule body.",
        "Imported rule notes.",
        "Local guide body.",
    ]
    .map(|body| {
        approved
            .find(body)
            .unwrap_or_else(|| panic!("missing {body}"))
    });
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(approved.contains("Approved shared rule."));
    assert!(approved.contains("Linked personal rule."));
    assert_eq!(approved.matches("Unconditional rule body.").count(), 1);
    for hidden in [
        "Scoped rule body.",
        "Outside scoped rule.",
        "Lazy rule body.",
        "metadata only",
    ] {
        assert!(!approved.contains(hidden), "unexpected {hidden}");
    }
}

#[test]
fn startup_imports_resolve_recursively_within_the_working_directory() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let cwd = root.join("work");
    std::fs::create_dir_all(cwd.join("Design Docs")).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::os::unix::fs::symlink("../outside.md", cwd.join("alias.md")).unwrap();
    for (name, body) in [
        ("outside.md", "Outside instructions."),
        (
            "work/Design Docs/first.md",
            "First instructions. @../second.md",
        ),
        (
            "work/second.md",
            "Second instructions. @CLAUDE.local.md @third.md",
        ),
        ("work/third.md", "Third instructions. @fourth.md"),
        ("work/fourth.md", "Fourth instructions. @fifth.md"),
        ("work/fifth.md", "Fifth instructions."),
        ("work/hidden.md", "Hidden instructions."),
        ("work/example.md", "Example instructions."),
        ("work/fence.md", "Fence instructions."),
        ("work/denied.md", "Denied instructions."),
    ] {
        std::fs::write(root.join(name), body).unwrap();
    }
    let local = InstructionSources {
        local: true,
        ..InstructionSources::default()
    };
    std::fs::write(
            cwd.join("CLAUDE.local.md"),
            format!(
                "Local instructions. @Design\\ Docs/first.md @alias.md @denied.md @missing.md\n<!-- Private note. @hidden.md -->\n`@example.md`\n~~~md\n@fence.md\n~~~\n@{}",
                root.join("outside.md").display()
            ),
        )
        .unwrap();

    let prompt = system_prompt_with_workspace_filter(&cwd, "base".into(), local, &|path| {
        path != cwd.join("denied.md")
    })
    .unwrap();
    let order = ["Local", "First", "Second", "Third", "Fourth"]
        .map(|label| prompt.find(&format!("{label} instructions.")).unwrap());
    assert!(order.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(prompt.matches("Local instructions.").count(), 1);
    assert!(prompt.contains("`@example.md`") && prompt.contains("\n@fence.md\n"));
    for excluded in [
        "Private note.",
        "Outside",
        "Fifth",
        "Hidden",
        "Example",
        "Fence",
        "Denied",
    ] {
        assert!(!prompt.contains(excluded), "unexpected {excluded}");
    }
    assert_eq!(InstructionSources::saved(&prompt), local);
    assert!(validate_saved_instructions(&prompt).is_ok());
}

#[test]
fn personal_guides_can_import_outside_the_config_directory_with_read_permission() {
    let workspace = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let config = root.join("config");
    std::fs::create_dir(&config).unwrap();
    let personal = root.join("personal.md");
    std::fs::write(&personal, "Operator conventions.").unwrap();
    std::os::unix::fs::symlink(&personal, config.join("alias.md")).unwrap();
    std::fs::write(
        config.join("CLAUDE.md"),
        format!("@alias.md @{}", personal.display()),
    )
    .unwrap();
    let render = |permits: &dyn Fn(&Path) -> bool| {
        system_prompt_with_user_filter(&config, "base".into(), permits).unwrap()
    };
    assert_eq!(
        render(&|_| true).matches("Operator conventions.").count(),
        1
    );
    assert!(!render(&|path| path != personal).contains("Operator conventions."));
}

#[test]
fn workspace_guides_fall_back_to_agents_and_reject_paths_outside_the_repository() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("repo");
    let cwd = root.join("app");
    std::fs::create_dir_all(cwd.join(".claude")).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join("AGENTS.md"), "root guide").unwrap();
    std::fs::write(cwd.join(".claude/AGENTS.md"), "app guide").unwrap();
    let load = || system_prompt_with_workspace(&cwd, "base".into());
    let prompt = load().unwrap();
    assert!(prompt.find("root guide").unwrap() < prompt.find("app guide").unwrap());

    let outside = outer.path().join("external.md");
    std::fs::write(&outside, "outside the repository").unwrap();
    std::os::unix::fs::symlink(outside, cwd.join("CLAUDE.md")).unwrap();
    assert!(
        load()
            .unwrap_err()
            .to_string()
            .contains("inside the workspace")
    );
}

#[test]
fn trusted_guides_are_local_utf8_and_share_one_byte_budget() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    let first = root.path().join("AGENTS.md");
    let second = root.path().join("CLAUDE.md");
    let load = || system_prompt_with(root.path(), INSTRUCTION_FILES);
    std::os::unix::fs::symlink(outside.path(), &first).unwrap();
    assert!(
        load()
            .unwrap_err()
            .to_string()
            .contains("inside the workspace")
    );
    std::fs::remove_file(&first).unwrap();
    std::os::unix::fs::symlink("local.md", &first).unwrap();
    std::fs::write(root.path().join("local.md"), vec![b'a'; INSTRUCTION_BYTES]).unwrap();
    assert!(load().is_ok());
    assert!(validate_saved_instructions(&load().unwrap()).is_ok());
    let oversized = format!(
        "\n\n<project_instructions file=\"AGENTS.md\">\n{}\n</project_instructions>",
        "x".repeat(2 * INSTRUCTION_BYTES)
    );
    assert!(validate_saved_instructions(&oversized).is_err());
    std::fs::write(&second, "界").unwrap();
    assert!(
        load()
            .unwrap_err()
            .to_string()
            .contains("CLAUDE.md: project instructions exceed")
    );
    std::fs::write(root.path().join("local.md"), [0xff]).unwrap();
    assert!(
        load()
            .unwrap_err()
            .to_string()
            .contains("AGENTS.md: expected UTF-8")
    );
}
