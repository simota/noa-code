use super::*;

#[test]
fn sdk_open_rejects_a_launch_alias_after_it_points_to_a_different_granted_root() {
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let cwd = folder.join("cwd");
    let initial = folder.join("initial");
    let other = folder.join("other");
    for directory in [&cwd, &initial, &other] {
        fs::create_dir(directory).unwrap();
    }
    fs::write(initial.join("file"), "first").unwrap();
    fs::write(other.join("file"), "second").unwrap();
    let alias = folder.join("alias");
    symlink(&initial, &alias).unwrap();
    let rules = super::PermissionRules::default();
    rules.add_directory(&cwd, &initial).unwrap();
    rules.add_directory(&cwd, &other).unwrap();
    let launch = [(alias.clone(), initial)];
    let through_alias = alias.join("file");
    let (_, shown) = rules
        .open_workspace_file(&cwd, &through_alias, &launch)
        .unwrap();
    assert_eq!(shown, through_alias);
    fs::remove_file(&alias).unwrap();
    symlink(&other, &alias).unwrap();
    let error = rules
        .open_workspace_file(&cwd, &through_alias, &launch)
        .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    assert!(
        rules
            .open_workspace_file(&cwd, &other.join("file"), &launch)
            .is_ok()
    );
}

#[test]
fn working_directory_write_limit_also_applies_in_bypass_mode() {
    let parent = tempfile::tempdir().unwrap();
    let parent = parent.path().canonicalize().unwrap();
    let cwd = parent.join("workspace");
    let outside = parent.join("outside");
    fs::create_dir(&cwd).unwrap();
    fs::create_dir(&outside).unwrap();
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            &cwd,
            &cwd,
            false,
            serde_json::json!({"permissions":{
                "allow":["Edit(*)"],
                "blockWritesOutsideWorkingDirectories":true,
            }})
            .as_object()
            .unwrap(),
        )
        .unwrap();
    rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let file = outside.join("marker");
    assert!(rules.file_changes(&cwd, &file, &file, true) == Access::Deny);
    let alias = cwd.join("alias");
    symlink(&outside, &alias).unwrap();
    assert!(rules.file_changes(&cwd, &alias.join("marker"), &file, true) == Access::Deny);
    assert!(rules.can_use_shell());
    rules.add_directory(&cwd, &outside).unwrap();
    assert!(rules.file_changes(&cwd, &file, &file, true) == Access::Allow);
}

#[tokio::test]
async fn a_subagent_worktree_keeps_parent_path_rules_and_tracks_permission_mode() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let origin = base.join("source");
    let worktree = base.join("worktree");
    for root in [&origin, &worktree] {
        fs::create_dir(root).unwrap();
        fs::write(root.join("note"), "before").unwrap();
        fs::write(root.join("private"), "local test file").unwrap();
    }
    let mut parent = PermissionRules::default();
    parent
        .add_settings(
            &origin,
            &origin,
            false,
            json!({
                "permissions": {
                    "defaultMode":"acceptEdits",
                    "blockReadsOutsideWorkingDirectories":true,
                    "blockWritesOutsideWorkingDirectories":true,
                    "deny":["Read(./private)"]
                }
            })
            .as_object()
            .unwrap(),
        )
        .unwrap();
    let rules = Arc::new(parent.for_subagent_worktree(WorktreePaths {
        origin: origin.clone(),
        root: worktree.clone(),
    }));
    let tools = default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        rules,
    );
    let cx = ToolContext {
        cwd: worktree.clone(),
    };
    let tool = |name: &str| tools.iter().find(|tool| tool.spec().name == name).unwrap();
    assert!(!tool("read").run(json!({"path":"note"}), &cx).await.is_error);
    assert!(
        tool("read")
            .run(json!({"path":"private"}), &cx)
            .await
            .is_error
    );
    assert!(
        !tool("write")
            .run(json!({"path":"note","content":"worktree edit"}), &cx)
            .await
            .is_error
    );
    assert!(
        tool("write")
            .run(
                json!({"path":origin.join("note"),"content":"should be refused"}),
                &cx
            )
            .await
            .is_error
    );
    parent.set_mode(Some(ClaudePermissionMode::Plan)).unwrap();
    assert!(!tool("write").available());
    assert_eq!(fs::read_to_string(origin.join("note")).unwrap(), "before");
    assert_eq!(
        fs::read_to_string(worktree.join("note")).unwrap(),
        "worktree edit"
    );
}

#[tokio::test]
async fn added_working_directories_grant_file_tools_without_allowing_symlink_escapes() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let cwd = base.join("workspace");
    let sibling = base.join("added");
    let outside = base.join("outside");
    for dir in [&cwd, &sibling, &outside] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("note"), "before").unwrap();
    }
    symlink(&outside, sibling.join("escape")).unwrap();
    let mut rules = PermissionRules::default();
    let settings = json!({"permissions":{
        "defaultMode":"acceptEdits", "blockReadsOutsideWorkingDirectories":true
    }});
    rules
        .add_settings(&cwd, &cwd, false, settings.as_object().unwrap())
        .unwrap();
    let rules = Arc::new(rules);
    let tools = default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| panic!("in-scope operations proceed without approval"),
        ProtectedPaths::default(),
        rules.clone(),
    );
    let cx = ToolContext { cwd };
    let tool = |name: &str| tools.iter().find(|tool| tool.spec().name == name).unwrap();
    assert!(
        tool("read")
            .run(json!({"path":"../added/note"}), &cx)
            .await
            .is_error
    );
    assert_eq!(
        rules.add_directory(&cx.cwd, Path::new("../added")).unwrap(),
        sibling
    );
    assert!(
        !tool("read")
            .run(json!({"path":"../added/note"}), &cx)
            .await
            .is_error
    );
    assert!(
        !tool("edit")
            .run(
                json!({"path":"../added/note","old":"before","new":"after"}),
                &cx
            )
            .await
            .is_error
    );
    for path in ["../outside/note", "../added/escape/note"] {
        assert!(tool("read").run(json!({"path":path}), &cx).await.is_error);
        assert!(
            tool("write")
                .run(json!({"path":path,"content":"bad"}), &cx)
                .await
                .is_error
        );
    }
    assert_eq!(fs::read_to_string(sibling.join("note")).unwrap(), "after");
    assert_eq!(fs::read_to_string(outside.join("note")).unwrap(), "before");
}

#[test]
fn restricted_file_tools_enforce_workspace_scope_before_grants_or_hooks() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let cwd = base.join("workspace");
    let additional = base.join("additional");
    let outside = base.join("outside");
    for path in [&cwd, &additional, &outside] {
        fs::create_dir(path).unwrap();
    }
    let file = outside.join("note.txt");
    fs::write(&file, "outside").unwrap();
    let linked = cwd.join("linked.txt");
    symlink(&file, &linked).unwrap();
    let mut rules = PermissionRules::default();
    rules.restrict_file_tools_to_workspace(cwd.clone());
    rules
        .set_mode(Some(ClaudePermissionMode::AcceptEdits))
        .unwrap();
    rules
        .add_allow_rules(&cwd, &cwd, ["Read", "Edit", "Write"])
        .unwrap();
    rules.add_directory(&cwd, &additional).unwrap();

    for requested in [&file, &linked] {
        assert!(
            rules.read_tool_access_with_hook(&cwd, requested, &file, false, true) == Access::Deny
        );
        assert!(rules.file_changes_with_hook(&cwd, requested, &file, true, true) == Access::Deny);
    }
    for root in [&cwd, &additional] {
        let path = root.join("note.txt");
        assert!(rules.read_tool_access(&cwd, &path, &path, false) == Access::Allow);
        assert!(rules.file_changes(&cwd, &path, &path, true) == Access::Allow);
    }
    assert!(rules.can_use_shell());
    assert!(!rules.permits_pane_workers());
}

#[test]
fn eval_reads_honor_file_denials_and_managed_only_settings() {
    let base = tempfile::tempdir().unwrap();
    let root = base.path().canonicalize().unwrap();
    let workspace = root.join("workspace");
    let file = root.join("fixture.txt");
    fs::create_dir(&workspace).unwrap();
    fs::write(&file, "fixture").unwrap();
    let pattern = format!("/{}", file.display());
    let rule = format!("Read({pattern})");
    let mut rules = PermissionRules::default();
    rules.restrict_file_tools_to_workspace(workspace.clone());
    rules.add_cli_allow_rules(&workspace, [&*rule]).unwrap();
    rules.add_eval_read_grants(&workspace, &[pattern]).unwrap();

    assert!(rules.open_eval_read(&file, &file).is_ok());
    rules.replace_managed_permissions(true, false, Vec::new(), None);
    assert!(rules.open_eval_read(&file, &file).is_err());

    rules.replace_managed_permissions(false, false, Vec::new(), None);
    let settings = json!({"permissions":{"deny":[rule]}});
    rules
        .add_settings(&workspace, &workspace, false, settings.as_object().unwrap())
        .unwrap();
    assert!(rules.open_eval_read(&file, &file).is_err());
}

#[tokio::test]
async fn grants_for_external_paths_require_both_names_to_match() {
    let directory = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let target = other.path().canonicalize().unwrap().join("target.txt");
    fs::write(&target, "external text").unwrap();
    symlink(&target, cwd.join("alias.txt")).unwrap();
    let mut rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::DontAsk)).unwrap();
    let read = format!("Read(/{})", target.display());
    let write = format!("Edit(/{})", target.display());
    rules
        .add_allow_rules(&cwd, &cwd, [read.as_str(), write.as_str()])
        .unwrap();
    let tools = default_tools_with_permissions(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
        Arc::new(rules),
    );
    let cx = ToolContext { cwd };
    let read = tools
        .iter()
        .find(|tool| tool.spec().name == "read")
        .unwrap();
    assert!(!read.run(json!({"path":target}), &cx).await.is_error);
    assert!(read.run(json!({"path":"alias.txt"}), &cx).await.is_error);
    let edit = tools
        .iter()
        .find(|tool| tool.spec().name == "edit")
        .unwrap();
    assert!(
        edit.run(
            json!({"path":"alias.txt","old":"external","new":"denied"}),
            &cx
        )
        .await
        .is_error
    );
    assert!(
        !edit
            .run(json!({"path":target,"old":"external","new":"updated"}), &cx)
            .await
            .is_error
    );
    assert_eq!(fs::read_to_string(target).unwrap(), "updated text");
}

#[tokio::test]
async fn rules_prevent_direct_search_symlink_and_write_access_to_denied_paths() {
    let directory = tempfile::tempdir().unwrap();
    let cwd = directory.path().canonicalize().unwrap();
    let restricted = cwd.join("nested/restricted");
    fs::create_dir_all(&restricted).unwrap();
    fs::write(restricted.join("blocked.txt"), "marker forbidden").unwrap();
    fs::write(cwd.join("ok.txt"), "marker visible").unwrap();
    symlink(restricted.join("blocked.txt"), cwd.join("alias.txt")).unwrap();
    fs::write(cwd.join("write-blocked.txt"), "original").unwrap();
    let mut rules = PermissionRules::default();
    let settings = json!({
        "permissions": {
            "allow":["Read(nested/restricted/blocked.txt)"],
            "ask":["Read(nested/restricted/blocked.txt)"],
            "deny":["Read(restricted/**)", "Edit(./write-blocked.txt)"]
        }
    });
    rules
        .add_settings(&cwd, &cwd, true, settings.as_object().unwrap())
        .unwrap();
    let tools = default_tools_with_permissions(
        PermissionMode::Full,
        |_| true,
        ProtectedPaths::default(),
        Arc::new(rules),
    );
    let cx = ToolContext { cwd: cwd.clone() };
    let tool = |name: &str| tools.iter().find(|tool| tool.spec().name == name).unwrap();
    assert!(tools.iter().all(|tool| tool.spec().name != "bash"));
    assert!(
        tool("read")
            .run(json!({"path":"alias.txt"}), &cx)
            .await
            .is_error
    );
    assert!(
        tool("read")
            .run(json!({"path":"nested/restricted/blocked.txt"}), &cx)
            .await
            .is_error
    );
    let search = tool("grep")
        .run(json!({"pattern":"marker", "output_mode":"content"}), &cx)
        .await;
    assert!(search.content.contains("marker visible"));
    assert!(!search.content.contains("forbidden"));
    let listing = tool("glob").run(json!({"pattern":"*.txt"}), &cx).await;
    let mut paths: Vec<_> = listing.content.lines().collect();
    paths.sort_unstable();
    assert_eq!(paths, ["ok.txt", "write-blocked.txt"]);
    assert!(
        tool("write")
            .run(
                json!({"path":"nested/restricted/new.txt","content":"denied"}),
                &cx
            )
            .await
            .is_error
    );
    assert!(
        tool("write")
            .run(json!({"path":"write-blocked.txt","content":"denied"}), &cx)
            .await
            .is_error
    );
    assert!(!restricted.join("new.txt").exists());
    assert_eq!(
        fs::read_to_string(cwd.join("write-blocked.txt")).unwrap(),
        "original"
    );
    assert!(
        !tool("write")
            .run(json!({"path":"new.txt","content":"allowed"}), &cx)
            .await
            .is_error
    );
}

#[test]
fn cd_uses_exact_directory_patterns_and_checks_symlink_hops() {
    use std::os::unix::fs::symlink;

    let dir = crate::tempdir().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("work/child/grandchild")).unwrap();
    std::fs::create_dir_all(root.join("elsewhere")).unwrap();
    symlink("elsewhere", root.join("blocked")).unwrap();
    symlink("blocked", root.join("shortcut")).unwrap();
    let mut rules = PermissionRules::default();
    rules
        .add_settings(
            root,
            root,
            false,
            serde_json::json!({"permissions":{
                "allow":["Cd(work/*)","Cd(elsewhere)"],
                "deny":["Cd(blocked)"]
            }})
            .as_object()
            .unwrap(),
        )
        .unwrap();
    assert_eq!(
        rules
            .change_directory_target(root, Path::new("work/child"))
            .unwrap(),
        root.join("work/child"),
    );
    assert!(
        rules
            .change_directory_target(root, Path::new("work/child/grandchild"))
            .is_err()
    );
    assert!(
        rules
            .change_directory_target(root, Path::new("shortcut"))
            .is_err()
    );
    assert_eq!(
        rules
            .change_directory_target(root, Path::new("elsewhere"))
            .unwrap(),
        root.join("elsewhere"),
    );
    rules.add_settings(
            root, root, true,
            serde_json::json!({"permissions":{"allow":["Cd(elsewhere)","Cd(work/child/grandchild)"]}})
                .as_object().unwrap(),
        ).unwrap();
    assert!(
        rules
            .change_directory_target(root, Path::new("work/child"))
            .is_err()
    );
    assert!(
        rules
            .change_directory_target(root, Path::new("work/child/grandchild"))
            .is_err()
    );
    assert!(
        rules
            .change_directory_target(root, Path::new("elsewhere"))
            .is_ok()
    );
}

#[test]
fn claude_job_dir_tmp_allows_write_and_edit_without_prompting() {
    let workspace = crate::tempdir().unwrap();
    let job_dir = crate::tempdir().unwrap();
    let job_tmp = job_dir.path().join("tmp");
    std::fs::create_dir_all(&job_tmp).unwrap();
    let scratch_file = job_tmp.join("notes.txt");
    let outside_file = job_dir.path().join("outside.txt");

    let rules = PermissionRules::default();
    rules.set_mode(Some(ClaudePermissionMode::Manual)).unwrap();
    assert!(
        rules.file_changes(workspace.path(), &scratch_file, &scratch_file, true) == Access::Ask
    );

    rules.set_job_dir(Some(job_dir.path()));
    assert!(
        rules.file_changes(workspace.path(), &scratch_file, &scratch_file, true) == Access::Allow
    );
    assert!(
        rules.file_changes(workspace.path(), &scratch_file, &scratch_file, false) == Access::Allow
    );
    assert!(
        rules.file_changes(workspace.path(), &outside_file, &outside_file, true) == Access::Ask
    );
}

#[test]
fn seatbelt_regexes_match_the_paths_their_deny_rules_match() {
    let fixture = tempfile::tempdir().unwrap();
    let cwd = fixture.path().canonicalize().unwrap();
    let patterns = [
        "./.env",
        "./.env.*",
        "./secrets/**",
        "./**/*credentials*.json",
        "./**/id_rsa*",
        "src/*.rs",
        "*.pem",
        "./docs/**/draft?.md",
        "./[ab]*/[!x].txt",
        "./a\\*b",
        "//etc/hosts",
        "**",
    ];
    let paths = [
        ".env",
        ".env.local",
        "a.env",
        "secrets",
        "secrets/key",
        "secrets/deep/key",
        "secretsx/key",
        "credentials.json",
        "x/y/aws-credentials.json",
        "x/credentials.json/inner",
        "credentials.yaml",
        "id_rsa",
        "k/id_rsa.pub",
        "src/main.rs",
        "src/nested/main.rs",
        "lib/src/main.rs",
        "cert.pem",
        "deep/dir/cert.pem",
        "docs/draft1.md",
        "docs/a/b/draft2.md",
        "docs/draft12.md",
        "apple/y.txt",
        "apple/x.txt",
        "cherry/y.txt",
        "a*b",
        "aXb",
    ];
    for pattern in patterns {
        let mut rules = FileRules::default();
        rules
            .add_permission(&cwd, &cwd, Some(pattern), Access::Deny)
            .unwrap();
        let regexes = rules
            .paths
            .iter()
            .map(|rule| regex::Regex::new(&rule.seatbelt_regex().unwrap()).unwrap())
            .collect::<Vec<_>>();
        let candidates = paths
            .iter()
            .map(|path| cwd.join(path))
            .chain([PathBuf::from("/etc/hosts"), PathBuf::from("/etc/hosts.d")]);
        for path in candidates {
            assert_eq!(
                regexes
                    .iter()
                    .any(|regex| regex.is_match(path.to_str().unwrap())),
                rules.access(&path, &path, false, None) == Access::Deny,
                "{pattern} against {}",
                path.display()
            );
        }
    }
}

#[test]
fn seatbelt_regex_is_refused_for_patterns_a_profile_string_cannot_hold() {
    let fixture = tempfile::tempdir().unwrap();
    let cwd = fixture.path().canonicalize().unwrap();
    for pattern in ["./quote\"d", "./[a\\]b", "./x/[!]", "./a[b"] {
        let mut rules = FileRules::default();
        rules
            .add_permission(&cwd, &cwd, Some(pattern), Access::Deny)
            .unwrap();
        assert!(
            rules
                .paths
                .iter()
                .all(|rule| rule.seatbelt_regex().is_none()),
            "{pattern}"
        );
    }
}
