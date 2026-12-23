use super::inventory::registered;
use super::temporary::Temporary;
use super::*;
use noa_code_core::file_lock::FileLock;
use std::fs;
use std::path::{Path, PathBuf};

use noa_code_tools::PermissionRules;
use serde_json::json;

use crate::managed_sessions::random_session_id;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "noa-worktree-test-{}",
            random_session_id().unwrap()
        ));
        fs::create_dir(&path).unwrap();
        let fixture = Self(path.canonicalize().unwrap());
        fixture.git(&fixture.0, &["init", "-q"]);
        fs::write(fixture.0.join("tracked.txt"), "initial").unwrap();
        fs::write(fixture.0.join(".gitignore"), "*.local\n").unwrap();
        fixture.git(&fixture.0, &["add", "tracked.txt", ".gitignore"]);
        fixture.commit(&fixture.0);
        fixture
    }

    fn git(&self, cwd: &Path, args: &[&str]) {
        success(git(cwd).args(args).output().unwrap()).unwrap();
    }

    fn commit(&self, cwd: &Path) {
        self.git(
            cwd,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "--allow-empty",
                "-qm",
                "fixture commit",
            ],
        );
    }

    fn temporary(&self) -> Temporary {
        let base = revision(&self.0, "HEAD").unwrap().unwrap();
        Repository::open(&self.0)
            .unwrap()
            .temporary(&base, |_, _, _| true)
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[tokio::test]
async fn worktree_status_neutralizes_configured_filters_and_fsmonitor() {
    let fixture = Fixture::new();
    let cwd = &fixture.0;
    fs::write(cwd.join(".gitattributes"), "*.txt filter=fixture\n").unwrap();
    fixture.git(
        cwd,
        &["config", "filter.fixture.clean", "touch filter-ran; cat"],
    );
    let monitor = cwd.join("fsmonitor-fixture");
    noa_code_tools::subprocess::write_executable(&monitor, "#!/bin/sh\ntouch fsmonitor-ran\n")
        .unwrap();
    fixture.git(
        cwd,
        &["config", "core.fsmonitor", monitor.to_str().unwrap()],
    );
    fs::write(cwd.join("tracked.txt"), "changed").unwrap();
    let (_, _, status) = worktree_status(cwd, cwd, &PermissionRules::default())
        .await
        .unwrap();
    assert!(!status.staged && status.modified && status.untracked);
    let snapshot = git_status_snapshot(cwd, &PermissionRules::default())
        .await
        .unwrap();
    assert!(snapshot.contains(" M tracked.txt"), "{snapshot}");
    assert!(snapshot.contains("fixture commit"), "{snapshot}");
    assert!(!cwd.join("filter-ran").exists());
    assert!(!cwd.join("fsmonitor-ran").exists());
    let mut restricted = PermissionRules::default();
    restricted
        .add_settings(
            cwd,
            cwd,
            false,
            json!({"permissions":{"deny":["Read(./tracked.txt)"]}})
                .as_object()
                .unwrap(),
        )
        .unwrap();
    assert!(git_status_snapshot(cwd, &restricted).await.is_none());
}

#[tokio::test]
async fn worktree_status_skips_a_repository_with_an_outside_worktree() {
    let fixture = Fixture::new();
    let outside = noa_code_tools::tempdir().unwrap();
    fs::write(outside.path().join("outside.txt"), "fixture").unwrap();
    fixture.git(
        &fixture.0,
        &["config", "core.worktree", outside.path().to_str().unwrap()],
    );
    assert!(
        worktree_status(&fixture.0, &fixture.0, &PermissionRules::default())
            .await
            .is_none()
    );
}

#[test]
fn a_removed_subagent_worktree_is_recreated_at_its_original_commit() {
    let fixture = Fixture::new();
    let worktree = fixture.temporary();
    let root = worktree.path.clone();
    let base = worktree.base.clone();
    let mut saved = worktree.record(&fixture.0).unwrap();
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Removed));
    saved.mark_removed();
    let mut saved = RecordedCheckout::decode(&saved.encode().unwrap()).unwrap();
    fs::write(fixture.0.join("tracked.txt"), "new main commit").unwrap();
    fixture.git(&fixture.0, &["add", "tracked.txt"]);
    fixture.commit(&fixture.0);
    fs::write(fixture.0.join(".worktreeinclude"), "fresh.local").unwrap();
    fs::write(fixture.0.join("fresh.local"), "main ignored file").unwrap();
    let resumed = saved.acquire(&fixture.0).unwrap();
    assert_eq!(resumed.path(), root);
    assert_eq!(revision(&root, "HEAD").unwrap(), Some(base));
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "initial"
    );
    assert!(!root.join("fresh.local").exists());
    assert!(verify_location(&root).is_err());
    assert!(matches!(resumed.finish(true).unwrap(), Cleanup::Removed));
    assert!(!root.exists());
}

#[test]
fn resuming_preserves_changes_and_does_not_steal_a_users_worktree_lock() {
    let fixture = Fixture::new();
    let worktree = fixture.temporary();
    let root = worktree.path.clone();
    let mut saved = worktree.record(&fixture.0).unwrap();
    fs::write(root.join("tracked.txt"), "staged changes").unwrap();
    fixture.git(&root, &["add", "tracked.txt"]);
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Kept));
    let path = root.to_str().unwrap();
    fixture.git(
        &fixture.0,
        &["worktree", "lock", "--reason", "user requested", path],
    );
    assert!(saved.acquire(&fixture.0).is_err());
    assert!(
        registration(&worktree_list(&fixture.0).unwrap(), &root)
            .unwrap()
            .any(|row| row == b"locked user requested")
    );
    fixture.git(&fixture.0, &["worktree", "unlock", path]);
    let resumed = saved.acquire(&fixture.0).unwrap();
    assert_eq!(
        fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "staged changes"
    );
    assert!(matches!(resumed.finish(true).unwrap(), Cleanup::Kept));
    assert_eq!(
        fs::read_to_string(fixture.0.join("tracked.txt")).unwrap(),
        "initial"
    );
}

#[test]
fn a_replacement_checkout_cannot_be_resumed_even_if_registered_at_the_same_path() {
    let fixture = Fixture::new();
    let worktree = fixture.temporary();
    let root = worktree.path.clone();
    let mut saved = worktree.record(&fixture.0).unwrap();
    assert!(matches!(worktree.finish(false).unwrap(), Cleanup::Kept));
    let path = root.to_str().unwrap();
    let name = root.file_name().unwrap().to_str().unwrap();
    let branch = format!("worktree-{name}");
    fixture.git(&fixture.0, &["worktree", "remove", path]);
    fixture.git(&fixture.0, &["worktree", "add", "-q", path, &branch]);
    assert!(
        saved
            .acquire(&fixture.0)
            .err()
            .unwrap()
            .to_string()
            .contains("has been replaced")
    );
    assert_eq!(verify_location(&root).unwrap(), Some(root));
}

#[test]
fn a_clean_subagent_worktree_and_its_generated_branch_are_removed() {
    let fixture = Fixture::new();
    let worktree = fixture.temporary();
    let path = worktree.path.clone();
    let reference = worktree.reference.clone();
    let records = worktree_list(&fixture.0).unwrap();
    assert!(
        registration(&records, &path)
            .unwrap()
            .any(|row| row == format!("locked {}", worktree.lock).as_bytes())
    );
    let unavailable = verify_location(&path).unwrap_err();
    assert!(unavailable.to_string().contains("active noa-code subagent"));
    fs::write(fixture.0.join("tracked.txt"), "main edit").unwrap();
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Removed));
    assert!(!path.exists());
    assert_eq!(revision(&fixture.0, &reference).unwrap(), None);
    assert!(!registered(&fixture.0).unwrap().contains(&path));
    assert_eq!(
        fs::read_to_string(fixture.0.join("tracked.txt")).unwrap(),
        "main edit"
    );
}

#[test]
fn subagent_cleanup_keeps_ignored_files_and_changes_hidden_by_index_flags() {
    let fixture = Fixture::new();
    let worktree = fixture.temporary();
    let path = worktree.path.clone();
    let reference = worktree.reference.clone();
    fs::write(path.join("artifact.local"), "ignored output").unwrap();
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Kept));
    assert_eq!(
        fs::read_to_string(path.join("artifact.local")).unwrap(),
        "ignored output"
    );
    assert_eq!(verify_location(&path).unwrap(), Some(path.clone()));
    assert!(revision(&fixture.0, &reference).unwrap().is_some());

    let worktree = fixture.temporary();
    let path = worktree.path.clone();
    fixture.git(&path, &["update-index", "--skip-worktree", "tracked.txt"]);
    fs::write(path.join("tracked.txt"), "hidden edit").unwrap();
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Kept));
    assert_eq!(
        fs::read_to_string(path.join("tracked.txt")).unwrap(),
        "hidden edit"
    );
}

#[test]
fn subagent_cleanup_preserves_new_commits_and_leaves_foreign_locks_intact() {
    let fixture = Fixture::new();
    let worktree = fixture.temporary();
    let path = worktree.path.clone();
    let reference = worktree.reference.clone();
    fixture.commit(&path);
    let commit = revision(&path, "HEAD").unwrap().unwrap();
    assert_ne!(commit, worktree.base);
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Kept));
    assert_eq!(revision(&fixture.0, &reference).unwrap(), Some(commit));
    assert_eq!(verify_location(&path).unwrap(), Some(path.clone()));

    let worktree = fixture.temporary();
    let path = worktree.path.clone();
    fixture.commit(&path);
    fixture.git(&path, &["reset", "--soft", &worktree.base]);
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Kept));
    assert_eq!(verify_location(&path).unwrap(), Some(path));

    let worktree = fixture.temporary();
    let path = worktree.path.clone();
    fixture.git(&fixture.0, &["worktree", "unlock", path.to_str().unwrap()]);
    fixture.git(
        &fixture.0,
        &[
            "worktree",
            "lock",
            "--reason",
            "user lock",
            path.to_str().unwrap(),
        ],
    );
    assert!(matches!(worktree.finish(true).unwrap(), Cleanup::Kept));
    let records = worktree_list(&fixture.0).unwrap();
    assert!(
        registration(&records, &path)
            .unwrap()
            .any(|row| row == b"locked user lock")
    );
}

#[test]
fn a_finished_hook_worktree_reopens_while_a_forked_child_still_holds_its_lock() {
    let area = noa_code_tools::tempdir().unwrap();
    let base = area.path().canonicalize().unwrap();
    let origin = base.join("origin");
    let root = base.join("isolated");
    fs::create_dir(&origin).unwrap();
    fs::create_dir(&root).unwrap();
    let checkout = SubagentCheckout::hook(&origin, root).unwrap();
    let mut recorded = checkout.record(&origin).unwrap();
    let child = crate::forked_child::ForkedChild::holding_descriptors();
    let finished = checkout.finish(true);
    let reopened = recorded.acquire(&origin);
    assert!(child.release().unwrap().success());
    assert!(matches!(finished.unwrap(), Cleanup::Kept));
    let reopened = reopened.unwrap();
    assert_eq!(reopened.path(), base.join("isolated"));
}

#[tokio::test]
async fn released_session_worktree_locks_are_free_while_forked_children_still_hold_them() {
    use crate::forked_child::ForkedChild;
    use session::SessionCheckout;
    let fixture = Fixture::new();
    let main = &fixture.0;
    let repository = Repository::open(main).unwrap();
    let (owner, existed) =
        SessionCheckout::named(&repository, Some("probe"), true, |_, _, _| false)
            .await
            .unwrap();
    assert!(!existed);
    let path = owner.path.clone();
    let visitor = SessionCheckout::existing(main, main, path.clone(), None).unwrap();
    let child = ForkedChild::holding_descriptors();
    drop(visitor);
    let exclusive = FileLock::try_exclusive(fs::File::open(&path).unwrap());
    assert!(child.release().unwrap().success());
    exclusive.unwrap();
    let removal = owner.prepare_removal(true).unwrap();
    let child = ForkedChild::holding_descriptors();
    drop(removal);
    let shared = FileLock::try_shared(fs::File::open(&path).unwrap());
    assert!(child.release().unwrap().success());
    shared.unwrap();
    let reopened = SessionCheckout::existing(main, main, path.clone(), None).unwrap();
    assert_eq!(reopened.path, path);
}
