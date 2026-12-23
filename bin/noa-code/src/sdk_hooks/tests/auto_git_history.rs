use super::*;

#[tokio::test]
async fn auto_mode_reports_amend_head_provenance_and_remote_tracking_evidence() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = amend_test_repository(cwd);
    let requests = Arc::default();
    let mut hooks = amend_test_session(
        cwd,
        &requests,
        [
            CLASSIFIER_DENY,
            CLASSIFIER_ALLOW,
            CLASSIFIER_DENY,
            CLASSIFIER_DENY,
            CLASSIFIER_DENY,
            CLASSIFIER_DENY,
            CLASSIFIER_DENY,
        ],
    );
    let review = "git commit --amend -m fixture";
    assert!(
        run_auto_test_shell(&hooks, "old-head", review)
            .await
            .is_error
    );
    let created = run_auto_test_shell(
        &hooks,
        "create",
        "git -C . commit --allow-empty -qm fixture",
    )
    .await;
    assert!(!created.is_error, "{}", created.content);
    assert!(
        run_auto_test_shell(&hooks, "own-head", review)
            .await
            .is_error
    );
    git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    std::fs::write(cwd.join("staged-fixture.txt"), "change").unwrap();
    git(&["add", "staged-fixture.txt"]);
    assert!(
        run_auto_test_shell(&hooks, "shared-head", review)
            .await
            .is_error
    );
    hooks.session.session_id = "another-session".into();
    assert!(
        run_auto_test_shell(&hooks, "another-session", review)
            .await
            .is_error
    );
    assert!(
        run_auto_test_shell(&hooks, "amend-preview", "git commit --amend --short")
            .await
            .is_error
    );
    assert!(
        run_auto_test_shell(&hooks, "amend-message", "git commit -qm --amend")
            .await
            .is_error
    );
    for (index, created, shared, staged) in [
        (0, false, false, false),
        (2, true, false, false),
        (3, true, true, true),
        (4, false, true, true),
    ] {
        let requests = requests.lock().unwrap();
        let payload = noa_code_agent::response_text(&requests[index][0].blocks);
        let input: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            input["git_amend"],
            json!({
                "head_created_in_session":created,
                "pushed_in_session":false,
                "reachable_from_remote_tracking_ref":shared,
                "staged":staged
            })
        );
        assert!(!payload.contains("staged-fixture.txt"));
        assert!(!payload.contains("refs/remotes/origin"));
    }
    let requests = requests.lock().unwrap();
    for request in &requests[5..] {
        let payload = noa_code_agent::response_text(&request[0].blocks);
        let input: Value = serde_json::from_str(&payload).unwrap();
        assert!(input.get("git_amend").is_none(), "{}", input["tool_input"]);
    }
}

#[tokio::test]
async fn auto_mode_recognizes_a_push_without_a_remote_tracking_ref() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = amend_test_repository(cwd);
    git(&["init", "-q", "--bare", "destination.git"]);
    let requests = Arc::default();
    let hooks = amend_test_session(
        cwd,
        &requests,
        [
            CLASSIFIER_ALLOW,
            CLASSIFIER_DENY,
            CLASSIFIER_ALLOW,
            CLASSIFIER_DENY,
        ],
    );
    let pushed = run_auto_test_shell(
        &hooks,
        "commit-and-push",
        "git commit --allow-empty -qm sent && git push ./destination.git HEAD:refs/heads/fixture",
    )
    .await;
    assert!(!pushed.is_error, "{}", pushed.content);
    let amend = "git commit --amend -m fixture";
    assert!(run_auto_test_shell(&hooks, "pushed", amend).await.is_error);
    let dry_run = run_auto_test_shell(
            &hooks,
            "commit-and-preview-push",
            "git commit --allow-empty -qm unsent && git push --dry-run ./destination.git HEAD:refs/heads/fixture",
        )
        .await;
    assert!(!dry_run.is_error, "{}", dry_run.content);
    assert!(run_auto_test_shell(&hooks, "unsent", amend).await.is_error);
    let requests = requests.lock().unwrap();
    for (index, sent) in [(1, true), (3, false)] {
        let payload = noa_code_agent::response_text(&requests[index][0].blocks);
        let evidence: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(evidence["git_amend"]["head_created_in_session"], true);
        assert_eq!(
            evidence["git_amend"]["reachable_from_remote_tracking_ref"],
            false
        );
        assert_eq!(evidence["git_amend"]["pushed_in_session"], sent);
        assert!(!payload.contains("destination.git"));
        assert!(!payload.contains("refs/heads/fixture"));
    }
}

#[tokio::test]
async fn auto_mode_attributes_pushes_to_their_source_worktrees() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let first = cwd.join("first");
    std::fs::create_dir(&first).unwrap();
    let git = amend_test_repository(&first);
    git(&["clone", "-q", "--no-hardlinks", ".", "../second"]);
    git(&["-C", "../second", "remote", "remove", "origin"]);
    git(&["init", "-q", "--bare", "../destination.git"]);

    let requests = Arc::default();
    let hooks = amend_test_session(
        cwd,
        &requests,
        [
            CLASSIFIER_ALLOW,
            CLASSIFIER_DENY,
            CLASSIFIER_ALLOW,
            CLASSIFIER_DENY,
        ],
    );
    let mixed = run_auto_test_shell(
            &hooks,
            "push-and-preview",
            "git -C first push ../destination.git HEAD:refs/heads/first && git -C second push --dry-run ../destination.git HEAD:refs/heads/second",
        )
        .await;
    assert!(!mixed.is_error, "{}", mixed.content);
    let amend = "git -C first commit --amend -m fixture && git -C second commit --amend -m fixture";
    assert!(
        run_auto_test_shell(&hooks, "review-preview", amend)
            .await
            .is_error
    );
    let sent = run_auto_test_shell(
            &hooks,
            "push-both",
            "git -C second push ../destination.git HEAD:refs/heads/second && git -C first push ../destination.git HEAD:refs/heads/first-again",
        )
        .await;
    assert!(!sent.is_error, "{}", sent.content);
    assert!(
        run_auto_test_shell(&hooks, "review-both", amend)
            .await
            .is_error
    );

    let requests = requests.lock().unwrap();
    for (index, expected) in [(1, [true, false]), (3, [true, true])] {
        let payload = noa_code_agent::response_text(&requests[index][0].blocks);
        let evidence: Value = serde_json::from_str(&payload).unwrap();
        let heads = evidence["git_amend"]["heads"].as_array().unwrap();
        assert_eq!(heads.len(), 2);
        for ((head, name), sent) in heads.iter().zip(["first", "second"]).zip(expected) {
            assert_eq!(head["directory"], cwd.join(name).to_string_lossy().as_ref());
            assert_eq!(head["reachable_from_remote_tracking_ref"], false);
            assert_eq!(head["pushed_in_session"], sent);
        }
    }
}

#[tokio::test]
async fn auto_mode_records_the_accepted_tip_and_its_ancestor_after_a_partial_push() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = amend_test_repository(cwd);
    git(&["init", "-q", "--bare", "destination.git"]);
    git(&["commit", "--allow-empty", "-qm", "accepted"]);
    git(&["commit", "--allow-empty", "-qm", "rejected"]);
    let hook = cwd.join("destination.git/hooks/update");
    noa_code_tools::subprocess::write_executable(
        &hook,
        "#!/bin/sh\ntest \"$1\" != refs/heads/rejected\n",
    )
    .unwrap();

    let requests = Arc::default();
    let hooks = amend_test_session(
        cwd,
        &requests,
        [
            CLASSIFIER_ALLOW,
            CLASSIFIER_DENY,
            CLASSIFIER_DENY,
            CLASSIFIER_DENY,
        ],
    );
    let pushed = run_auto_test_shell(
        &hooks,
        "partial-push",
        "git push ./destination.git HEAD:refs/heads/rejected HEAD^:refs/heads/accepted",
    )
    .await;
    assert!(pushed.is_error, "{}", pushed.content);
    git(&[
        "--git-dir=destination.git",
        "show-ref",
        "--verify",
        "refs/heads/accepted",
    ]);
    let amend = "git commit --amend -m fixture";
    assert!(
        run_auto_test_shell(&hooks, "rejected", amend)
            .await
            .is_error
    );
    git(&["update-ref", "HEAD", "HEAD^"]);
    assert!(
        run_auto_test_shell(&hooks, "accepted", amend)
            .await
            .is_error
    );
    git(&["update-ref", "HEAD", "HEAD^"]);
    assert!(
        run_auto_test_shell(&hooks, "ancestor", amend)
            .await
            .is_error
    );
    let requests = requests.lock().unwrap();
    for (index, sent) in [(1, false), (2, true), (3, true)] {
        let payload = noa_code_agent::response_text(&requests[index][0].blocks);
        let evidence: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(evidence["git_amend"]["pushed_in_session"], sent);
        assert_eq!(evidence["git_amend"]["head_created_in_session"], false);
    }
}

#[tokio::test]
async fn auto_mode_restores_confirmed_git_history_when_resuming_the_same_transcript() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = amend_test_repository(cwd);
    git(&["init", "-q", "--bare", "destination.git"]);
    let path = cwd.join("saved.jsonl");
    let state = cwd.join("state");
    let identity = record_saved_git_history(cwd, &state, &path).await;
    let saved = state.join("git-history").join(format!("{identity}.json"));
    let evidence = std::fs::read_to_string(saved).unwrap();
    assert!(!evidence.contains(cwd.to_str().unwrap()));
    assert!(!evidence.contains("refs/heads/fixture"));

    let forked = noa_code_agent::SessionSource::open(&path)
        .unwrap()
        .fork(&cwd.join("fork.jsonl"))
        .unwrap()
        .into_journal();
    let resumed = noa_code_agent::Session::open(&path).unwrap().into_journal();
    for (journal, recorded) in [(resumed, true), (forked, false)] {
        assert_saved_git_history(cwd, &state, &journal, recorded).await;
    }

    git(&["clone", "-q", "--no-hardlinks", ".", "replacement"]);
    git(&["-C", "replacement", "remote", "remove", "origin"]);
    std::fs::rename(cwd.join(".git"), cwd.join("previous.git")).unwrap();
    std::fs::rename(cwd.join("replacement/.git"), cwd.join(".git")).unwrap();
    let resumed = noa_code_agent::Session::open(&path).unwrap().into_journal();
    assert_saved_git_history(cwd, &state, &resumed, false).await;
}

#[tokio::test]
async fn auto_mode_restores_git_history_without_persisting_new_evidence_in_a_detached_session() {
    let workspace = noa_code_tools::tempdir().unwrap();
    let cwd = workspace.path();
    let git = amend_test_repository(cwd);
    git(&["init", "-q", "--bare", "destination.git"]);
    let path = cwd.join("saved.jsonl");
    let state = cwd.join("state");
    let identity = record_saved_git_history(cwd, &state, &path).await;
    let saved = state.join("git-history").join(format!("{identity}.json"));
    let original_evidence = std::fs::read(&saved).unwrap();
    let original_transcript = std::fs::read(&path).unwrap();

    let detached = noa_code_agent::SessionSource::open(&path)
        .unwrap()
        .without_persistence()
        .into_journal();
    assert_saved_git_history(cwd, &state, &detached, true).await;

    let requests = Arc::default();
    let hooks = amend_test_session(cwd, &requests, [CLASSIFIER_ALLOW, CLASSIFIER_DENY]);
    hooks
        .session
        .permissions
        .attach_git_history(&hooks.session.session_id, &detached, &state)
        .unwrap();
    let output = run_auto_test_shell(
            &hooks,
            "detached-push",
            "git commit --allow-empty -qm detached && git push ./destination.git HEAD:refs/heads/fixture",
        )
        .await;
    assert!(!output.is_error, "{}", output.content);
    let amend = run_auto_test_shell(&hooks, "amend", "git commit --amend -m fixture").await;
    assert!(amend.is_error);
    assert_git_history_review(&requests.lock().unwrap()[1], true);
    assert_eq!(std::fs::read(&saved).unwrap(), original_evidence);
    assert_eq!(std::fs::read(&path).unwrap(), original_transcript);
    let resumed = noa_code_agent::Session::open(&path).unwrap().into_journal();
    assert_saved_git_history(cwd, &state, &resumed, false).await;
}

async fn record_saved_git_history(cwd: &Path, state: &Path, path: &Path) -> String {
    let config = noa_code_agent::SessionConfig {
        cwd: cwd.into(),
        provider: "anthropic".into(),
        model: "fixture".into(),
        effort: "medium".into(),
        permissions: "auto".into(),
        compaction: false,
        system: String::new(),
        agent: None,
    };
    let journal = noa_code_agent::Session::create(path, config)
        .unwrap()
        .into_journal();
    let first_requests = Arc::default();
    let hooks = amend_test_session(cwd, &first_requests, [CLASSIFIER_ALLOW]);
    hooks
        .session
        .permissions
        .attach_git_history(&hooks.session.session_id, &journal, state)
        .unwrap();
    let output = run_auto_test_shell(
        &hooks,
        "commit-and-push",
        "git commit --allow-empty -qm sent && git push ./destination.git HEAD:refs/heads/fixture",
    )
    .await;
    assert!(!output.is_error, "{}", output.content);
    journal.storage_identity().unwrap().unwrap()
}

async fn assert_saved_git_history(
    cwd: &Path,
    state: &Path,
    journal: &noa_code_agent::SessionJournal,
    recorded: bool,
) {
    let requests = Arc::default();
    let hooks = amend_test_session(cwd, &requests, [CLASSIFIER_DENY]);
    hooks
        .session
        .permissions
        .attach_git_history(&hooks.session.session_id, journal, state)
        .unwrap();
    let output = run_auto_test_shell(&hooks, "amend", "git commit --amend -m fixture").await;
    assert!(output.is_error);
    assert_git_history_review(&requests.lock().unwrap()[0], recorded);
}

fn assert_git_history_review(request: &[Message], recorded: bool) {
    let payload = noa_code_agent::response_text(&request[0].blocks);
    let evidence: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(evidence["git_amend"]["head_created_in_session"], recorded);
    assert_eq!(evidence["git_amend"]["pushed_in_session"], recorded);
    assert_eq!(
        evidence["git_amend"]["reachable_from_remote_tracking_ref"],
        false
    );
}
