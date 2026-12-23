use super::*;

#[tokio::test]
async fn auto_mode_reports_worktree_changes_before_reviewing_a_discard_command() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    git(&["init", "-q"]);
    git(&["config", "status.showUntrackedFiles", "no"]);
    std::fs::write(cwd.join("tracked.txt"), "staged").unwrap();
    git(&["add", "tracked.txt"]);
    std::fs::write(cwd.join("tracked.txt"), "modified").unwrap();
    let untracked = cwd.join("untracked-fixture\npath.txt");
    std::fs::write(&untracked, "untracked").unwrap();
    let nested = cwd.join("nested");
    std::fs::create_dir(&nested).unwrap();
    git(&["-C", "nested", "init", "-q"]);
    std::fs::create_dir(cwd.join("subdir")).unwrap();

    let root_status = json!({"staged":true,"modified":true,"untracked":true});
    let nested_status = json!({
        "directory":nested.canonicalize().unwrap(),
        "staged":false,"modified":false,"untracked":false
    });
    let mut root_worktree = root_status.clone();
    root_worktree["directory"] = json!(cwd.canonicalize().unwrap());
    let both_worktrees = json!({"worktrees":[root_worktree, nested_status],"unresolved":false});
    let partial_worktrees = json!({"worktrees":[root_worktree],"unresolved":true});
    let cases = [
        ("discard", "git reset --hard", Some(&root_status)),
        ("nested", "git -C nested reset --hard", Some(&nested_status)),
        ("ordinary", "printf review-fixture", None),
        (
            "cd",
            "cd -- ./nested && git reset --hard",
            Some(&nested_status),
        ),
        (
            "nested-cd",
            "bash -c 'cd ./nested && git reset --hard'",
            Some(&nested_status),
        ),
        (
            "unconditional",
            "cd ./nested; git reset --hard",
            Some(&Value::Null),
        ),
        (
            "branch",
            "true || cd ./nested && git reset --hard",
            Some(&Value::Null),
        ),
        (
            "multiline",
            "true; cd ./nested &&\n# review\ncommand git reset --hard > review.out",
            Some(&nested_status),
        ),
        (
            "environment",
            "CDPATH=/outside cd nested && git reset --hard",
            Some(&Value::Null),
        ),
        (
            "subshell-cd",
            "(cd ./nested && git reset --hard)",
            Some(&nested_status),
        ),
        (
            "subshell-parent",
            "(cd ./nested) && git reset --hard",
            Some(&root_status),
        ),
        (
            "subshell-inherit",
            "cd ./nested && (git reset --hard)",
            Some(&nested_status),
        ),
        (
            "subshell-redirection",
            "(cd ./nested && (git reset --hard)) > group.out",
            Some(&nested_status),
        ),
        (
            "subshell-both",
            "(cd ./nested && git reset --hard) && git reset --hard",
            Some(&both_worktrees),
        ),
        (
            "subdirectory-alias",
            "git reset --hard && git -C subdir reset --hard",
            Some(&root_status),
        ),
        (
            "known-and-dynamic",
            r#"git reset --hard && (cd "$dynamic" && git reset --hard)"#,
            Some(&partial_worktrees),
        ),
        (
            "known-and-unavailable",
            "git reset --hard && git -C missing reset --hard",
            Some(&partial_worktrees),
        ),
        (
            "known-and-overridden",
            "git reset --hard && GIT_DIR=./metadata git reset --hard",
            Some(&partial_worktrees),
        ),
        (
            "subshell-env",
            "(export GIT_DIR=./metadata; git reset --hard) && git reset --hard",
            Some(&partial_worktrees),
        ),
        (
            "override-in-argument",
            "printf '%s' 'GIT_DIR=' && git reset --hard",
            Some(&root_status),
        ),
        (
            "substitution-cd",
            r#"printf '%s' "$(cd ./nested && git reset --hard)""#,
            Some(&nested_status),
        ),
        (
            "substitution-parent",
            r#"printf '%s' "$(cd ./nested)" && git reset --hard"#,
            Some(&root_status),
        ),
    ];
    let mut hooks = auto_test_session(cwd, []);
    let requests = Arc::new(Mutex::new(Vec::new()));
    hooks.session.auto_classifier = Some(Classifier::new(
        Box::new(HookTestClient {
            replies: Mutex::new(
                (0..cases.len())
                    .map(|_| Response {
                        blocks: vec![Block::Text(CLASSIFIER_DENY.into())],
                        stop: StopReason::EndTurn,
                        cached_input_tokens: None,
                    })
                    .collect(),
            ),
            requests: requests.clone(),
        }),
        "classifier-fixture".into(),
        hooks.session.background.clone(),
        crate::settings::Settings::default().auto_mode_policy(None),
    ));
    for (id, command, _) in cases {
        let result = run_auto_test_shell(&hooks, id, command).await;
        assert!(result.is_error);
        assert!(
            result.content.contains("Fixture requires review"),
            "{}",
            result.content
        );
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), cases.len());
    for ((_, command, expected), request) in cases.into_iter().zip(requests.iter()) {
        let payload = noa_code_agent::response_text(&request[0].blocks);
        let input: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(input["tool_input"]["command"], command);
        assert_eq!(input.get("worktree_status"), expected, "{command}");
        assert!(!payload.contains("untracked-fixture"), "{command}");
    }
    assert_eq!(std::fs::read_to_string(untracked).unwrap(), "untracked");
    assert_eq!(
        std::fs::read_to_string(cwd.join("tracked.txt")).unwrap(),
        "modified"
    );
    assert!(!nested.join("review.out").exists());
    assert!(!cwd.join("group.out").exists());
}

#[tokio::test]
async fn auto_mode_records_each_commit_created_by_a_successful_git_chain() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = amend_test_repository(cwd);
    std::fs::create_dir(cwd.join("child")).unwrap();
    std::fs::write(cwd.join("fixture.txt"), "change").unwrap();
    let requests = Arc::default();
    let hooks = amend_test_session(
        cwd,
        &requests,
        [CLASSIFIER_ALLOW, CLASSIFIER_DENY, CLASSIFIER_DENY],
    );
    let created = run_auto_test_shell(
            &hooks,
            "create-both",
            "git add fixture.txt && git commit -qm first && (cd child && git -C . commit --allow-empty -qm second)",
        )
        .await;
    assert!(!created.is_error, "{}", created.content);
    let amend = "git commit --amend -m fixture";
    assert!(run_auto_test_shell(&hooks, "second", amend).await.is_error);
    git(&["update-ref", "HEAD", "HEAD^"]);
    assert!(run_auto_test_shell(&hooks, "first", amend).await.is_error);
    for request in &requests.lock().unwrap()[1..] {
        let payload = noa_code_agent::response_text(&request[0].blocks);
        let evidence: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(evidence["git_amend"]["head_created_in_session"], true);
    }
}

#[tokio::test]
async fn auto_mode_records_commits_in_independent_git_lists() {
    assert_amend_provenance_for_git_sequence(
        "git add fixture.txt; git commit --message=first; git commit --allow-empty -qm second",
        false,
    )
    .await;
}

#[tokio::test]
async fn auto_mode_records_a_commit_before_a_later_command_fails() {
    for command in [
        "git commit --allow-empty -qm first && git add missing.txt && git commit --allow-empty -m skipped",
        "git commit --allow-empty -qm first; false",
    ] {
        assert_amend_provenance_for_git_sequence(command, true).await;
    }
}

async fn assert_amend_provenance_for_git_sequence(command: &str, expect_error: bool) {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let _git = amend_test_repository(cwd);
    std::fs::write(cwd.join("fixture.txt"), "change").unwrap();
    let requests = Arc::default();
    let hooks = amend_test_session(cwd, &requests, [CLASSIFIER_ALLOW, CLASSIFIER_DENY]);
    let outcome = run_auto_test_shell(&hooks, "create", command).await;
    assert_eq!(outcome.is_error, expect_error, "{}", outcome.content);
    let amend = run_auto_test_shell(&hooks, "amend", "git commit --amend -m fixture").await;
    assert!(amend.is_error);
    let requests = requests.lock().unwrap();
    let payload = noa_code_agent::response_text(&requests[1][0].blocks);
    let evidence: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(evidence["git_amend"]["head_created_in_session"], true);
}

#[tokio::test]
async fn auto_mode_does_not_claim_a_parallel_commit_with_the_same_subject() {
    assert_amend_provenance_with_parallel_commit("pre-commit", 1, false).await;
}

#[tokio::test]
async fn auto_mode_identifies_its_own_commit_before_a_parallel_commit_with_the_same_subject() {
    assert_amend_provenance_with_parallel_commit("post-commit", 0, true).await;
}

async fn assert_amend_provenance_with_parallel_commit(
    hook_name: &str,
    hook_exit: u8,
    created_in_session: bool,
) {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = amend_test_repository(cwd);
    assert!(
        std::process::Command::new("mkfifo")
            .current_dir(cwd)
            .args(["start-other", "other-done"])
            .status()
            .unwrap()
            .success()
    );
    let hook = cwd.join(".git/hooks").join(hook_name);
    noa_code_tools::subprocess::write_executable(
            &hook,
            format!("#!/bin/sh\nprintf 'start\\n' > start-other\nread -r result < other-done\nexit {hook_exit}\n"),
        )
        .unwrap();
    let mut parallel = tokio::process::Command::new("sh")
            .current_dir(cwd)
            .arg("-c")
            .arg("read -r start < start-other; git -c core.hooksPath=/dev/null commit --allow-empty -qm same; status=$?; printf '%s\\n' \"$status\" > other-done; exit \"$status\"")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
    let requests = Arc::default();
    let hooks = amend_test_session(
        cwd,
        &requests,
        [CLASSIFIER_ALLOW, CLASSIFIER_DENY, CLASSIFIER_DENY],
    );
    let attempted =
        run_auto_test_shell(&hooks, "attempt", "git commit --allow-empty -qm same").await;
    assert_eq!(
        attempted.is_error, !created_in_session,
        "{}",
        attempted.content
    );
    assert!(parallel.wait().await.unwrap().success());
    let amend = run_auto_test_shell(&hooks, "amend", "git commit --amend -m fixture").await;
    assert!(amend.is_error);
    git(&["update-ref", "HEAD", "HEAD^"]);
    let amend = run_auto_test_shell(&hooks, "prior", "git commit --amend -m fixture").await;
    assert!(amend.is_error);
    let requests = requests.lock().unwrap();
    for (request, created) in requests[1..].iter().zip([false, created_in_session]) {
        let payload = noa_code_agent::response_text(&request[0].blocks);
        let evidence: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(evidence["git_amend"]["head_created_in_session"], created);
    }
}

#[tokio::test]
async fn auto_mode_records_commits_after_bash_and_monitor_workers_finish() {
    for use_monitor in [false, true] {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let _git = amend_test_repository(cwd);
        let requests = Arc::default();
        let hooks = amend_test_session(cwd, &requests, [CLASSIFIER_ALLOW, CLASSIFIER_DENY]);
        let tasks = hooks.session.background.clone();
        let (_, bash) = noa_code_tools::default_tools_with_plan_and_shell(
            PermissionMode::WorkspaceWrite,
            |_| false,
            ProtectedPaths::default(),
            hooks.session.rules.clone(),
            None,
        );
        let bash = bash.unwrap();
        let command = "git commit --allow-empty -qm background";
        let (tool, input): (Box<dyn noa_code_core::Tool>, _) = if use_monitor {
            (
                Box::new(crate::shell_mode::Monitor {
                    bash,
                    tasks: tasks.clone(),
                    max_ms: 600_000,
                    proxy: Default::default(),
                    policy: Default::default(),
                }),
                json!({"command":command,"description":"Commit fixture"}),
            )
        } else {
            (
                Box::new(crate::shell_mode::AgentBash {
                    bash,
                    tasks: tasks.clone(),
                    key: Default::default(),
                    limits: None,
                    isolated_process: false,
                }),
                json!({"command":command,"run_in_background":true}),
            )
        };
        let launched = run_test_tool(&hooks, "background", tool.as_ref(), input).await;
        assert!(!launched.is_error, "{}", launched.content);
        assert!(tasks.wait_for_report().await);
        let events = tasks.events();
        let [
            crate::background_tasks::Event::Started(started),
            crate::background_tasks::Event::Finished { sdk },
        ] = events.as_slice()
        else {
            panic!("expected a completed background job");
        };
        assert_eq!(sdk["status"], "completed");
        std::fs::remove_file(started["output_file"].as_str().unwrap()).unwrap();
        let amend = run_auto_test_shell(&hooks, "amend", "git commit --amend -m fixture").await;
        assert!(amend.is_error);
        let requests = requests.lock().unwrap();
        let payload = noa_code_agent::response_text(&requests[1][0].blocks);
        let evidence: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(evidence["git_amend"]["head_created_in_session"], true);
    }
}
