use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use noa_code_tools::PermissionRules;
use serde_json::{Value, json};

use super::branch_watch::branch_status_fields;
use super::records::{save_requests, saved_urls};
use super::*;
use crate::{settings, worktree};

#[test]
fn footer_refreshes_after_push_and_review_updates() {
    for command in [
        "git -C checkout push origin HEAD",
        "cd checkout && gh pr merge 42",
        "glab mr approve 42",
    ] {
        assert!(changes_branch_status(command), "{command}");
    }
    for command in ["git status", "gh pr view 42", "glab mr list"] {
        assert!(!changes_branch_status(command), "{command}");
    }
}

#[test]
fn status_line_uses_the_open_github_request_for_the_expected_branch() {
    let result = json!({
        "url":"https://github.com/team/app/pull/42",
        "state":"OPEN",
        "headRefName":"feature",
        "reviewDecision":"CHANGES_REQUESTED"
    });
    assert_eq!(
        branch_status_fields(Forge::GitHub, "github.com", "feature", &result),
        Some(
            json!({"number":42,"url":"https://github.com/team/app/pull/42","review_state":"changes_requested"})
        )
    );
    assert!(branch_status_fields(Forge::GitHub, "github.com", "other", &result).is_none());
    let mut merged = result;
    merged["state"] = json!("MERGED");
    assert!(branch_status_fields(Forge::GitHub, "github.com", "feature", &merged).is_none());
}

#[test]
fn status_line_marks_an_open_github_request_without_a_review_as_pending() {
    let result = json!({
        "url":"https://github.com/team/app/pull/42",
        "state":"OPEN",
        "headRefName":"feature",
        "reviewDecision":null
    });
    let status = branch_status_fields(Forge::GitHub, "github.com", "feature", &result).unwrap();
    assert_eq!(status["review_state"], "pending");
}

#[test]
fn status_line_uses_gitlab_mergeability_and_draft_status() {
    let mut result = json!({
        "web_url":"https://git.example.test/team/sub/app/-/merge_requests/71",
        "state":"opened",
        "source_branch":"feature",
        "detailed_merge_status":"mergeable",
        "draft":false
    });
    let fields = |result: &Value| {
        branch_status_fields(Forge::GitLab, "git.example.test", "feature", result).unwrap()
    };
    assert_eq!(
        fields(&result),
        json!({
            "number":71,"url":"https://git.example.test/team/sub/app/-/merge_requests/71",
            "kind":"mr","review_state":"approved"
        })
    );
    result["detailed_merge_status"] = json!("not_approved");
    assert_eq!(fields(&result)["review_state"], "pending");
    result["draft"] = json!(true);
    assert_eq!(fields(&result)["review_state"], "draft");
    assert!(branch_status_fields(Forge::GitLab, "other.test", "feature", &result).is_none());
}

#[test]
fn status_line_accepts_the_tracked_fork_and_rejects_an_unrelated_head() {
    let branch = CurrentBranch {
        local: "topic".into(),
        remote: "topic".into(),
        host: "github.com".into(),
        project: "https://github.com/fork-owner/app".into(),
        known_forge: Some(Forge::GitHub),
    };
    let fields = json!({"url":"https://github.com/upstream/app/pull/42"});
    let mut result = json!({
        "headRepository": {"name":"app"},
        "headRepositoryOwner": {"login":"fork-owner"}
    });
    assert!(branch.matches_repository(Forge::GitHub, &fields, &result));
    result["headRepositoryOwner"]["login"] = json!("unrelated");
    assert!(!branch.matches_repository(Forge::GitHub, &fields, &result));
    assert!(!branch.matches_repository(Forge::GitHub, &fields, &Value::Null));
}

#[tokio::test]
async fn status_line_resolves_the_only_remote_of_an_untracked_branch() {
    let fixture = Fixture::new();
    let git = |args: &[&str]| {
        let result = worktree::git(&fixture.0).args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    git(&["init", "--quiet", "--initial-branch=feature"]);
    git(&[
        "remote",
        "add",
        "company",
        "git@git.example.test:team/app.git",
    ]);
    let branch = CurrentBranch::read(&fixture.0).await.unwrap();
    assert_eq!(branch.remote, "feature");
    assert_eq!(branch.project, "https://git.example.test/team/app");
    git(&[
        "remote",
        "add",
        "backup",
        "git@git.example.test:team/backup.git",
    ]);
    assert!(CurrentBranch::read(&fixture.0).await.is_none());
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        Self(noa_code_tools::tempdir().unwrap().keep())
    }

    fn gh(&self, script: &str) -> PathBuf {
        let gh = self.0.join("gh");
        noa_code_tools::subprocess::write_executable(&gh, format!("#!/bin/sh\n{script}")).unwrap();
        gh
    }

    fn urls(&self) -> Vec<String> {
        let record = settings::read_object(&path(&self.0), &self.0).unwrap();
        saved_urls(&record).map(str::to_owned).collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture_program(lookup: &Path, forge: Forge) -> Programs<'_> {
    let missing = OsStr::new("/nonexistent/noa-forge-fixture");
    match forge {
        Forge::GitHub => Programs {
            github: lookup.as_os_str(),
            gitlab: missing,
        },
        Forge::GitLab => Programs {
            github: missing,
            gitlab: lookup.as_os_str(),
        },
    }
}

async fn completed(tracker: &mut Tracker, job: &Path, cwd: &Path, gh: &Path, command: &str) {
    let (directory, event) = inspect(cwd, command, "").unwrap();
    tracker
        .observe(
            job,
            directory,
            event,
            fixture_program(gh, Forge::GitHub),
            &PermissionRules::default(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn checkout_looks_up_the_original_request_with_its_repository_override() {
    let fixture = Fixture::new();
    let gh = fixture.gh(r#"
            [ "$*" = 'pr view --json url,state,isDraft,reviewDecision,mergeStateStatus,statusCheckRollup --repo team/app -- 584' ] || exit 2
            [ "$GH_PROMPT_DISABLED" = '1' ] || exit 3
            printf '%s\n' '{"url":"https://github.com/team/app/pull/584","state":"OPEN"}'
        "#);
    completed(
        &mut Tracker::default(),
        &fixture.0,
        &fixture.0,
        &gh,
        "gh pr checkout --branch local-review 584 --repo team/app",
    )
    .await;
    assert_eq!(fixture.urls(), ["https://github.com/team/app/pull/584"]);
}

#[tokio::test]
async fn checkout_keeps_the_link_when_check_information_is_inaccessible() {
    let fixture = Fixture::new();
    let gh = fixture.gh(r#"
            case "$*" in
                'pr view --json url,state,isDraft,reviewDecision,mergeStateStatus,statusCheckRollup -- 584')
                    printf '%s\n' 'GraphQL: Resource not accessible (repository.pullRequest.statusCheckRollup)' >&2
                    exit 1
                    ;;
                'pr view --json url,state -- 584')
                    printf '%s\n' '{"url":"https://github.com/team/app/pull/584","state":"OPEN"}'
                    ;;
                *) exit 2 ;;
            esac
        "#);
    completed(
        &mut Tracker::default(),
        &fixture.0,
        &fixture.0,
        &gh,
        "gh pr checkout 584",
    )
    .await;
    let request = Request::parse("https://github.com/team/app/pull/584").unwrap();
    assert_eq!(
        read(&path(&fixture.0)).unwrap().unwrap().get(&request),
        Some(&Status::Unknown)
    );
}

#[tokio::test]
async fn push_retries_its_destination_after_later_commands_in_the_same_directory() {
    let fixture = Fixture::new();
    let checkout = fixture.0.join("checkout");
    fs::create_dir(&checkout).unwrap();
    let gh = fixture.gh(r#"
            [ "$*" = 'pr view --json url,state,isDraft,reviewDecision,mergeStateStatus,statusCheckRollup -- publish/topic' ] || exit 2
            printf '%s\n' "$PWD" >> lookups
            [ -f ready ] || exit 1
            printf '%s\n' '{"url":"https://github.com/team/app/pull/585","state":"OPEN"}'
        "#);
    let mut tracker = Tracker::default();
    completed(
        &mut tracker,
        &fixture.0,
        &fixture.0,
        &gh,
        "cd checkout && git push -u origin +HEAD:refs/heads/publish/topic",
    )
    .await;
    completed(&mut tracker, &fixture.0, &fixture.0, &gh, "git status").await;
    assert!(!fixture.0.join("lookups").exists());
    assert!(fixture.urls().is_empty());
    for _ in 0..4 {
        completed(
            &mut tracker,
            &fixture.0,
            &fixture.0,
            &gh,
            "git -C checkout status",
        )
        .await;
    }
    assert!(fixture.urls().is_empty());
    fs::write(checkout.join("ready"), "").unwrap();
    completed(
        &mut tracker,
        &fixture.0,
        &checkout,
        &gh,
        "curl https://example.test",
    )
    .await;
    assert_eq!(fixture.urls(), ["https://github.com/team/app/pull/585"]);
    completed(&mut tracker, &fixture.0, &checkout, &gh, "git status").await;
    assert_eq!(
        fs::read_to_string(checkout.join("lookups"))
            .unwrap()
            .lines()
            .count(),
        6
    );
}

#[tokio::test]
async fn a_closed_pull_request_is_not_added_and_the_push_lookup_expires() {
    let fixture = Fixture::new();
    let gh = fixture.gh(r#"
            printf '%s\n' "$*" >> lookups
            printf '%s\n' '{"url":"https://github.com/team/app/pull/586","state":"CLOSED"}'
        "#);
    let mut tracker = Tracker::default();
    completed(
        &mut tracker,
        &fixture.0,
        &fixture.0,
        &gh,
        "git push origin topic",
    )
    .await;
    for _ in 0..7 {
        completed(&mut tracker, &fixture.0, &fixture.0, &gh, "gh pr list").await;
    }
    assert!(fixture.urls().is_empty());
    assert_eq!(
        fs::read_to_string(fixture.0.join("lookups"))
            .unwrap()
            .lines()
            .count(),
        6
    );
}

#[tokio::test]
async fn refresh_replaces_a_known_request_status_and_preserves_it_on_lookup_failure() {
    let fixture = Fixture::new();
    let url = "https://github.com/team/app/pull/586";
    let request = Request::parse(url).unwrap();
    let gh = fixture.gh(r#"
            printf '%s\n' '{"url":"https://github.com/team/app/pull/586","state":"OPEN","isDraft":false,"reviewDecision":"REVIEW_REQUIRED","mergeStateStatus":"BLOCKED","statusCheckRollup":[]}'
        "#);
    let (_, event) = inspect(&fixture.0, "gh pr create", url).unwrap();
    let rules = PermissionRules::default();
    Tracker::default()
        .observe(
            &fixture.0,
            fixture.0.clone(),
            event,
            fixture_program(&gh, Forge::GitHub),
            &rules,
        )
        .await
        .unwrap();
    let stored = || read(&path(&fixture.0)).unwrap().unwrap()[&request];
    assert_eq!(stored(), Status::ReviewRequired);
    let gh = fixture.gh(r#"
            printf '%s\n' '{"url":"https://github.com/team/app/pull/586","state":"MERGED"}'
        "#);
    refresh(
        &fixture.0,
        &fixture.0,
        fixture_program(&gh, Forge::GitHub),
        &rules,
    )
    .await
    .unwrap();
    assert_eq!(stored(), Status::Merged);
    let gh = fixture.gh("exit 1");
    let (_, event) = inspect(&fixture.0, "gh pr comment 586", url).unwrap();
    Tracker::default()
        .observe(
            &fixture.0,
            fixture.0.clone(),
            event,
            fixture_program(&gh, Forge::GitHub),
            &rules,
        )
        .await
        .unwrap();
    assert_eq!(stored(), Status::Merged);
}

#[tokio::test]
async fn gitlab_checkout_links_an_mr_and_refreshes_its_pipeline_status() {
    let fixture = Fixture::new();
    let url = "https://code.example/parent/team/app/-/merge_requests/42";
    let request = Request::parse(url).unwrap();
    let cli = fixture.gh(r#"
            test "$*" = 'mr view --output json --repo https://code.example/parent/team/app -- 42' || exit 2
            printf '%s\n' '{"web_url":"https://code.example/parent/team/app/-/merge_requests/42","state":"opened","draft":false,"detailed_merge_status":"not_approved","head_pipeline":{"status":"success"}}'
        "#);
    let (directory, event) = inspect(
        &fixture.0,
        "glab mr checkout 42 --worktree checkout -R https://code.example/parent/team/app",
        "Changed to branch review",
    )
    .unwrap();
    let mut tracker = Tracker::default();
    let rules = PermissionRules::default();
    tracker
        .observe(
            &fixture.0,
            directory,
            event,
            fixture_program(&cli, Forge::GitLab),
            &rules,
        )
        .await
        .unwrap();
    let saved = || {
        read(&path(&fixture.0))
            .unwrap()
            .unwrap()
            .get(&request)
            .copied()
    };
    assert_eq!(saved(), Some(Status::ReviewRequired));
    let cli = fixture.gh(r#"
            test "$*" = 'mr view --output json --repo https://code.example/parent/team/app -- 42' || exit 2
            printf '%s\n' '{"web_url":"https://code.example/parent/team/app/-/merge_requests/42","state":"opened","draft":false,"detailed_merge_status":"ci_must_pass","head_pipeline":{"status":"failed"}}'
        "#);
    refresh(
        &fixture.0,
        &fixture.0,
        fixture_program(&cli, Forge::GitLab),
        &rules,
    )
    .await
    .unwrap();
    assert_eq!(saved(), Some(Status::ChecksFailed));
}

#[tokio::test]
async fn a_reported_mr_keeps_its_status_when_glab_returns_a_different_request() {
    let fixture = Fixture::new();
    let url = "https://code.example/team/app/-/merge_requests/42";
    let request = Request::parse(url).unwrap();
    save_requests(
        &fixture.0,
        [(request.clone(), Status::ReviewRequired)].into(),
    )
    .unwrap();
    let cli = fixture.gh(r#"
            printf '%s\n' '{"web_url":"https://code.example/unrelated/app/-/merge_requests/42","state":"opened","draft":false,"detailed_merge_status":"mergeable"}'
        "#);
    let (directory, event) = inspect(&fixture.0, "glab mr update 42", url).unwrap();
    Tracker::default()
        .observe(
            &fixture.0,
            directory,
            event,
            fixture_program(&cli, Forge::GitLab),
            &PermissionRules::default(),
        )
        .await
        .unwrap();
    let saved = read(&path(&fixture.0)).unwrap().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved.get(&request), Some(&Status::ReviewRequired));
}
