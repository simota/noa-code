use super::*;

#[test]
fn explicit_additional_roots_load_native_skills_and_preserve_primary_command_precedence() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let extra = cwd.join("extra");
    std::fs::create_dir_all(extra.join(".claude/skills/from-extra")).unwrap();
    std::fs::create_dir_all(extra.join(".claude/commands")).unwrap();
    std::fs::create_dir_all(cwd.join(".claude/commands")).unwrap();
    std::fs::write(
        extra.join(".claude/skills/from-extra/SKILL.md"),
        "extra skill",
    )
    .unwrap();
    std::fs::write(extra.join(".claude/commands/check.md"), "extra command").unwrap();
    std::fs::write(cwd.join(".claude/commands/check.md"), "primary command").unwrap();
    let files = ContextFiles::with_workspace_directories(
        &cwd,
        &[],
        Some("skills"),
        None,
        Arc::default(),
        &[extra],
    );
    assert_eq!(files.load_skill("from-extra").unwrap(), "extra skill");
    assert_eq!(files.load_skill("check").unwrap(), "primary command");
}

#[tokio::test]
async fn adding_a_subdirectory_exposes_its_commands_to_existing_context_tools() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let child = cwd.join("child");
    std::fs::create_dir_all(child.join(".claude/commands")).unwrap();
    std::fs::write(child.join(".claude/commands/build.md"), "child build").unwrap();
    let rules = Arc::new(PermissionRules::default());
    let files = ContextFiles::with_permission_rules(&cwd, &[], Some("skills"), None, rules.clone());
    let tool = files.clone();
    assert!(!tool.spec().description.contains("skill:build"));
    assert!(files.add_workspace_directory(&child).unwrap());
    assert!(!files.add_workspace_directory(&child).unwrap());
    assert!(rules.additional_directories().is_empty());
    assert!(tool.spec().description.contains("skill:build"));
    assert_eq!(
        tool.run(json!({"name":"skill:build"}), &ToolContext { cwd })
            .await,
        ToolOutput::ok("child build").with_invoked_skill("build")
    );
}

#[test]
fn removing_a_workspace_directory_revokes_access_and_refreshes_skills() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let cwd = root.join("work");
    let removed = root.join("removed");
    let retained = removed.join("retained");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::create_dir_all(removed.join(".claude/skills/report")).unwrap();
    std::fs::create_dir(&retained).unwrap();
    let report = removed.join(".claude/skills/report/SKILL.md");
    std::fs::write(
        &report,
        "---\nname: report\ndescription: Report\n---\nReport contents",
    )
    .unwrap();
    let kept = retained.join("keep.txt");
    std::fs::write(&kept, "retained").unwrap();

    let rules = Arc::new(PermissionRules::default());
    rules.add_directory(&cwd, &removed).unwrap();
    let settings = json!({"permissions":{"additionalDirectories":[removed, retained]}});
    let layer = crate::FilePermissions::compile(
        &cwd,
        &cwd,
        false,
        settings.as_object().unwrap(),
        &serde_json::Map::new(),
    )
    .unwrap();
    rules.replace_file_permissions(cwd.join("settings.json"), layer);
    let files = ContextFiles::with_workspace_directories(
        &cwd,
        &[],
        Some("skills"),
        None,
        rules.clone(),
        std::slice::from_ref(&removed),
    );
    files.watch_skill_reloads(true);
    assert!(files.user_skill("report"));
    assert!(rules.open_workspace_file(&cwd, &report, &[]).is_ok());
    let policy = || {
        rules.subagent_policy(
            crate::PermissionMode::WorkspaceWrite,
            &crate::ProtectedPaths::default(),
        )
    };
    let before = policy();

    files.remove_workspace_directory(&removed);
    assert!(files.explicit_workspace_directories().is_empty());
    assert!(files.watched_skill_paths().is_empty());
    assert!(!files.user_skill("report"));
    assert_ne!(policy(), before);
    assert_eq!(rules.additional_directories(), [retained]);
    assert!(!files.is_workspace_directory(&report));
    assert!(rules.open_workspace_file(&cwd, &report, &[]).is_err());
    assert!(rules.open_workspace_file(&cwd, &kept, &[]).is_ok());

    assert!(files.add_workspace_directory(&removed).unwrap());
    assert!(files.user_skill("report"));
    assert!(rules.open_workspace_file(&cwd, &report, &[]).is_ok());
}

#[test]
fn adding_a_directory_refuses_a_path_retargeted_during_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let cwd = root.join("work");
    let removed = root.join("requested");
    let other = root.join("other");
    for directory in [&cwd, &removed, &other] {
        std::fs::create_dir(directory).unwrap();
    }
    let rules = Arc::new(PermissionRules::default());
    let files = ContextFiles::with_permission_rules(&cwd, &[], Some("skills"), None, rules.clone());
    let canonical = PermissionRules::directory_target(&cwd, &removed).unwrap();
    std::fs::remove_dir(&removed).unwrap();
    std::os::unix::fs::symlink(&other, &removed).unwrap();
    assert!(files.add_workspace_directory(&canonical).is_err());
    assert!(rules.additional_directories().is_empty());
    assert!(files.explicit_workspace_directories().is_empty());
}

#[test]
fn sdk_roots_are_recorded_immediately_and_their_skills_load_on_request() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let registered = cwd.join("registered");
    let later = cwd.join("later");
    std::fs::create_dir_all(registered.join(".claude/commands")).unwrap();
    std::fs::write(
        registered.join(".claude/commands/scoped.md"),
        "registered command",
    )
    .unwrap();
    std::fs::create_dir(&later).unwrap();
    let rules = Arc::new(PermissionRules::default());
    let files = ContextFiles::with_permission_rules(&cwd, &[], Some("skills"), None, rules.clone());

    assert!(
        files
            .register_workspace_directory(&registered, false)
            .unwrap()
    );
    assert_eq!(
        rules.additional_directories().as_slice(),
        std::slice::from_ref(&registered)
    );
    assert!(!files.user_skill("scoped"));
    assert!(files.register_workspace_directory(&later, true).unwrap());
    assert_eq!(rules.additional_directories(), [registered, later]);
    assert_eq!(files.load_skill("scoped").unwrap(), "registered command");
}

#[tokio::test]
async fn project_context_loads_named_guides_and_skills() {
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(cwd.join("skills/check")).unwrap();
    std::fs::write(cwd.join("features.md"), "feature map").unwrap();
    let skill = "---\nname: check\ndescription: Run checks\n---\nDetailed skill";
    std::fs::write(cwd.join("skills/check/SKILL.md"), skill).unwrap();
    let files = ContextFiles::new(&cwd, &["features.md".into()], "skills");
    assert!(files.summary().contains("skill:check"));
    assert!(!files.spec().description.contains("Run checks"));
    assert_eq!(
        files
            .skills()
            .find(|(name, _)| *name == "check")
            .map(|(_, desc)| desc),
        Some("Run checks".into())
    );
    assert_eq!(files.load_skill("check").unwrap(), skill);
    let cx = ToolContext { cwd };
    assert_eq!(
        files.run(json!({"name":"skill:check"}), &cx).await,
        ToolOutput::ok(skill).with_invoked_skill("check")
    );
    assert_eq!(
        files.run(json!({"name":"features.md"}), &cx).await,
        ToolOutput::ok("feature map")
    );
    assert!(files.run(json!({"name":"../other"}), &cx).await.is_error);
    let guides = files.without_skills();
    assert!(guides.skills().next().is_none());
    assert!(!guides.spec().description.contains("skill:check"));
    assert!(
        guides
            .run(json!({"name":"skill:check"}), &cx)
            .await
            .is_error
    );
    assert_eq!(
        guides.run(json!({"name":"features.md"}), &cx).await,
        ToolOutput::ok("feature map")
    );
}
