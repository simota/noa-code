use super::*;

#[test]
fn watching_native_skills_keeps_rejected_versions_across_other_reloads() {
    let root = crate::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let folder = cwd.join(".claude/skills");
    let write = |name: &str, description: &str, body: &str| {
        let directory = folder.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("SKILL.md");
        std::fs::write(
            &path,
            format!("---\nname: {name}\ndescription: {description}\n---\n{body}"),
        )
        .unwrap();
        path
    };
    let first = write("sample", "Original", "Approved text");
    let files = ContextFiles::new(&cwd, &[], "skills");
    files.watch_skill_reloads(true);
    write("sample", "Rejected", "Unapproved text");
    let added = write("other", "Added", "Another skill");
    files.apply_skill_reloads(vec![files.prepare_skill_reload(added)]);
    assert_eq!(
        files.skills().collect::<BTreeMap<_, _>>(),
        BTreeMap::from([
            ("other".into(), "Added".into()),
            ("sample".into(), "Original".into())
        ]),
    );
    assert!(
        files
            .load_skill("sample")
            .unwrap()
            .ends_with("Approved text")
    );
    std::fs::remove_dir_all(first.parent().unwrap()).unwrap();
    files.reload_skills();
    assert!(
        files
            .load_skill("sample")
            .unwrap()
            .ends_with("Approved text")
    );
    files.apply_skill_reloads(vec![files.prepare_skill_reload(first)]);
    assert_eq!(
        files.load_skill("sample").unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
}

#[test]
fn native_skills_take_precedence_over_commands_and_are_found_from_subdirectories() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    for path in [
        ".claude/commands/admin",
        ".claude/skills/check",
        "app/.claude/skills/check",
    ] {
        std::fs::create_dir_all(root.join(path)).unwrap();
    }
    std::fs::write(root.join(".claude/commands/check.md"), "Old command").unwrap();
    std::fs::write(root.join(".claude/commands/admin/run.md"), "Maintenance").unwrap();
    std::fs::write(root.join(".claude/skills/check/SKILL.md"), "Root skill").unwrap();
    std::fs::write(
        root.join("app/.claude/skills/check/SKILL.md"),
        "Local skill",
    )
    .unwrap();
    let files = ContextFiles::new(&root.join("app"), &[], "skills");
    assert_eq!(
        files.render_skill("check", "42").unwrap().as_deref(),
        Some("Root skill\n\nARGUMENTS: 42")
    );
    assert_eq!(
        files.render_skill("app:check", "").unwrap().as_deref(),
        Some("Local skill")
    );
    assert_eq!(
        files.render_skill("admin:run", "").unwrap().as_deref(),
        Some("Maintenance")
    );
}

#[tokio::test]
async fn personal_skills_override_project_skills_and_keep_the_project_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let config = root.join("config");
    let project = root.join("project");
    let cwd = project.join("app");
    for path in [
        "config/commands",
        "config/skills/check",
        "project/.git",
        "project/.claude/skills/check",
        "project/.claude/skills/fix",
        "project/app/.claude/skills/check",
    ] {
        std::fs::create_dir_all(root.join(path)).unwrap();
    }
    for (path, text) in [
        ("config/commands/check.md", "Old personal command"),
        ("config/commands/fix.md", "Old personal command"),
        ("config/commands/release.md", "Release $0"),
        (
            "config/skills/check/SKILL.md",
            "---\ndescription: Personal check\n---\nCheck $0 in ${CLAUDE_PROJECT_DIR} using ${CLAUDE_SKILL_DIR}",
        ),
        ("project/.claude/skills/check/SKILL.md", "Project check"),
        ("project/.claude/skills/fix/SKILL.md", "Project fix"),
        (
            "project/app/.claude/skills/check/SKILL.md",
            "Nested project check",
        ),
    ] {
        std::fs::write(root.join(path), text).unwrap();
    }
    let files = ContextFiles::with_skill_sources(&cwd, &[], Some("skills"), Some(&config));
    let expected = format!(
        "Check 42 in {} using {}",
        project.display(),
        config.join("skills/check").display()
    );
    assert_eq!(
        files.render_skill("check", "42").unwrap().as_deref(),
        Some(expected.as_str())
    );
    assert_eq!(
        files
            .run(
                json!({"name":"skill:check","arguments":"42"}),
                &ToolContext { cwd }
            )
            .await,
        ToolOutput::ok(expected).with_invoked_skill("check")
    );
    assert!(files.summary().contains("skill:check — Personal check"));
    assert_eq!(
        files.render_skill("app:check", "").unwrap().as_deref(),
        Some("Nested project check")
    );
    assert_eq!(
        files.render_skill("fix", "").unwrap().as_deref(),
        Some("Project fix")
    );
    assert_eq!(
        files.render_skill("release", "v1").unwrap().as_deref(),
        Some("Release v1")
    );
}

#[cfg(unix)]
#[test]
fn personal_skill_folders_can_link_to_shared_skills() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let config = root.join("config");
    let shared = root.join("shared");
    let skill = config.join("skills/check");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::create_dir(&shared).unwrap();
    std::fs::write(shared.join("SKILL.md"), "Shared skill").unwrap();
    std::os::unix::fs::symlink(&shared, &skill).unwrap();
    let files = ContextFiles::with_skill_sources(&root, &[], None, Some(&config));
    assert_eq!(
        files.render_skill("check", "").unwrap().as_deref(),
        Some("Shared skill")
    );

    std::fs::remove_file(&skill).unwrap();
    let other = root.join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(other.join("SKILL.md"), "Different target").unwrap();
    std::os::unix::fs::symlink(&other, &skill).unwrap();
    assert!(files.render_skill("check", "").is_err());
}

#[test]
fn policy_skills_load_with_highest_precedence_and_survive_plain_skill_lock() {
    let workspace = crate::tempdir().unwrap();
    let root = workspace.path();
    let project_skill = root.join(".claude/skills/deploy");
    let policy_root = root.join("managed/.claude/skills");
    let policy_skill = policy_root.join("deploy");
    std::fs::create_dir_all(&project_skill).unwrap();
    std::fs::create_dir_all(&policy_skill).unwrap();
    std::fs::write(
        project_skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: Project deploy\n---\nProject body\n",
    )
    .unwrap();
    std::fs::write(
        policy_skill.join("SKILL.md"),
        "---\nname: deploy\ndescription: Enterprise policy deploy\n---\nPolicy body\n",
    )
    .unwrap();

    let without_policy = ContextFiles::with_skill_sources(root, &[], Some("skills"), None);
    assert!(
        without_policy
            .render_skill("deploy", "")
            .unwrap()
            .unwrap()
            .contains("Project body")
    );

    let with_policy = ContextFiles::with_skill_sources(root, &[], Some("skills"), None)
        .with_policy_skills_dir(Some(policy_root));
    assert!(
        with_policy
            .render_skill("deploy", "")
            .unwrap()
            .unwrap()
            .contains("Policy body")
    );
    with_policy.replace_plugins(Vec::new().into(), (false, false), true);
    assert!(
        with_policy
            .render_skill("deploy", "")
            .unwrap()
            .unwrap()
            .contains("Policy body")
    );
}
