use std::fs::Permissions;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::time::{Duration, SystemTime};

use noa_code_core::{Tool, ToolContext};
use serde_json::json;

use super::restore::changed_lines;
use super::*;
use crate::edit::FileChange;

const FIRST: &str = "b93e1c31-930c-4ffe-9a29-19e9abe28d7f";
const SECOND: &str = "f0b87ac2-b229-43f0-9723-8357a8fbf208";

fn fixture() -> (tempfile::TempDir, FileCheckpoints, ToolContext) {
    let fixture = tempfile::tempdir().unwrap();
    let workspace = fixture.path().canonicalize().unwrap().join("project");
    fs::create_dir(&workspace).unwrap();
    let store = FileCheckpoints::new(
        fixture.path().join("state"),
        workspace.clone(),
        Arc::default(),
        PermissionMode::WorkspaceWrite,
        ProtectedPaths::default(),
    );
    (fixture, store, ToolContext { cwd: workspace })
}

fn write_tool() -> FileChange {
    FileChange::write(
        PermissionMode::WorkspaceWrite,
        |_| false,
        ProtectedPaths::default(),
    )
}

fn set_activity(store: &FileCheckpoints, id: &str, time: SystemTime) {
    let path = FileCheckpoints::location(&store.directory, id)
        .unwrap()
        .with_extension("activity");
    File::open(path).unwrap().set_modified(time).unwrap();
}

fn hours(hours: u64) -> Duration {
    Duration::from_secs(3_600 * hours)
}

fn checkpoint_ids(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("acbddd00-0000-4000-8000-{index:012x}"))
        .collect()
}

fn publish_next(store: &FileCheckpoints, timeline: &[String]) {
    let (id, history) = timeline.split_last().unwrap();
    drop(
        store
            .begin_with_history(id, history.iter().map(String::as_str))
            .unwrap(),
    );
    store
        .publish_window(timeline.iter().map(String::as_str))
        .unwrap();
}

#[test]
fn rolling_window_keeps_a_saved_branch_until_it_also_drops_the_checkpoint() {
    let (_fixture, store, _) = fixture();
    let ids = checkpoint_ids(RETAINED_TURNS + 2);
    for count in 1..=RETAINED_TURNS {
        publish_next(&store, &ids[..count]);
    }
    let fork = |copy: fn() -> io::Result<()>| {
        FileCheckpoints::copy_window(&store.directory, &ids[RETAINED_TURNS - 1], copy)
    };
    assert!(fork(|| Err(io::Error::from(ErrorKind::AlreadyExists))).is_err());
    fork(|| Ok(())).unwrap();
    publish_next(&store, &ids[..=RETAINED_TURNS]);
    assert!(store.resume(&ids[0]).unwrap().is_some());
    let mut branch = ids[..RETAINED_TURNS].to_vec();
    branch.push(ids[RETAINED_TURNS + 1].clone());
    publish_next(&store, &branch);
    assert!(store.resume(&ids[0]).unwrap().is_none());
    assert!(store.changes_since(&ids[1], &branch).unwrap().is_empty());
}

#[test]
fn rolling_window_retries_a_retired_backup_after_its_active_lease_ends() {
    let (_fixture, store, _) = fixture();
    let ids = checkpoint_ids(RETAINED_TURNS + 2);
    for count in 1..=RETAINED_TURNS {
        publish_next(&store, &ids[..count]);
    }
    let active = store.resume(&ids[0]).unwrap().unwrap();
    publish_next(&store, &ids[..=RETAINED_TURNS]);
    assert!(store.load(&ids[0]).unwrap().is_some());
    drop(active);
    publish_next(&store, &ids);
    assert!(store.load(&ids[0]).unwrap().is_none());
    assert!(store.load(&ids[1]).unwrap().is_none());
}

#[tokio::test]
async fn rolling_window_compacts_retired_manifests_to_each_files_first_snapshot() {
    let (_fixture, store, cx) = fixture();
    let ids = checkpoint_ids(RETAINED_TURNS + 2);
    fs::write(cx.cwd.join("first.txt"), "initial first").unwrap();
    fs::write(cx.cwd.join("second.txt"), "initial second").unwrap();
    let first = store.begin(&ids[0], None).unwrap();
    let edit = with_checkpoint(
        Some(first),
        write_tool().run(json!({"path":"first.txt","content":"changed first"}), &cx),
    )
    .await;
    assert!(!edit.is_error, "{}", edit.content);
    store
        .publish_window(ids[..1].iter().map(String::as_str))
        .unwrap();

    let second = store.begin(&ids[1], Some(&ids[0])).unwrap();
    let edit = with_checkpoint(
        Some(second),
        write_tool().run(json!({"path":"second.txt","content":"changed second"}), &cx),
    )
    .await;
    assert!(!edit.is_error, "{}", edit.content);
    store
        .publish_window(ids[..2].iter().map(String::as_str))
        .unwrap();
    assert_eq!(store.load(&ids[1]).unwrap().unwrap().files.len(), 2);

    for count in 3..=ids.len() {
        publish_next(&store, &ids[..count]);
    }
    for (id, name, original) in [
        (&ids[0], "first.txt", b"initial first".as_slice()),
        (&ids[1], "second.txt", b"initial second".as_slice()),
    ] {
        let first = store.load(id).unwrap().unwrap();
        assert_eq!(first.files.len(), 1);
        assert_eq!(
            first.files[&cx.cwd.join(name)]
                .original
                .as_ref()
                .unwrap()
                .bytes,
            original
        );
    }
    let tail = &ids[2..];
    assert!(store.changes_since(&ids[0], &ids).is_err());
    fs::write(cx.cwd.join("first.txt"), "external edit").unwrap();
    assert_eq!(
        store
            .restore(store.changes_since(&tail[0], tail).unwrap())
            .unwrap()
            .files,
        1
    );
    assert_eq!(
        fs::read_to_string(cx.cwd.join("first.txt")).unwrap(),
        "changed first"
    );
}

#[test]
fn sweep_expires_inactive_backups_in_the_workspace_and_keeps_legacy_manifests() {
    let (_fixture, store, _) = fixture();
    let legacy = "eac33bc3-df3f-4806-98fd-f3fa81291399";
    let now = SystemTime::UNIX_EPOCH + hours(96);
    let age = hours(48);
    let mut foreign = store.clone();
    foreign.workspace = foreign.workspace.join("another");
    drop(store.begin(FIRST, None).unwrap());
    drop(foreign.begin(SECOND, None).unwrap());
    drop(store.begin(legacy, None).unwrap());
    let old = now - hours(72);
    set_activity(&store, FIRST, old);
    set_activity(&foreign, SECOND, old);
    let legacy_path = FileCheckpoints::location(&store.directory, legacy).unwrap();
    File::open(&legacy_path).unwrap().set_modified(old).unwrap();
    fs::remove_file(legacy_path.with_extension("activity")).unwrap();

    store.sweep_at(age, now).unwrap();

    assert!(store.resume(FIRST).unwrap().is_none());
    assert!(foreign.resume(SECOND).unwrap().is_some());
    assert!(store.resume(legacy).unwrap().is_some());
}

#[test]
fn a_new_prompt_renews_the_retained_window_including_shared_branch_checkpoints() {
    let (_fixture, store, _) = fixture();
    let now = SystemTime::UNIX_EPOCH + hours(96);
    let age = hours(24);
    let ids = checkpoint_ids(RETAINED_TURNS + 1);
    for id in &ids[..RETAINED_TURNS] {
        drop(store.begin(id, None).unwrap());
        set_activity(&store, id, now - hours(48));
    }
    drop(
        store
            .begin_with_history(
                &ids[RETAINED_TURNS],
                ids[..RETAINED_TURNS].iter().map(String::as_str),
            )
            .unwrap(),
    );
    store.sweep_at(age, now).unwrap();

    assert!(store.resume(&ids[0]).unwrap().is_none());
    let tail = ids[1..].to_vec();
    assert!(store.changes_since(&tail[0], &tail).unwrap().is_empty());
    assert!(
        store
            .changes_since(&tail[0], &tail[..tail.len() - 1])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_finished_backup_expires_with_an_inherited_descriptor() {
    let (_fixture, store, _) = fixture();
    let now = SystemTime::UNIX_EPOCH + hours(96);
    let checkpoint = store.begin(FIRST, None).unwrap();
    let inherited = checkpoint.0.activity.as_ref().unwrap().try_clone().unwrap();
    drop(checkpoint);
    set_activity(&store, FIRST, now - hours(48));
    store.sweep_at(hours(24), now).unwrap();
    drop(inherited);
    assert!(store.resume(FIRST).unwrap().is_none());
}

#[tokio::test]
async fn an_expired_backup_is_kept_while_recording_or_prepared_for_restore() {
    let (_fixture, store, cx) = fixture();
    let now = SystemTime::UNIX_EPOCH + hours(96);
    let age = hours(24);
    let target = cx.cwd.join("sample.txt");
    fs::write(&target, "original").unwrap();
    let active = store.begin(FIRST, None).unwrap();
    let output = with_checkpoint(
        Some(active.clone()),
        write_tool().run(json!({"path":"sample.txt","content":"changed"}), &cx),
    )
    .await;
    assert!(!output.is_error, "{}", output.content);
    set_activity(&store, FIRST, now - hours(48));
    store.sweep_at(age, now).unwrap();
    let plan = store.changes_since(FIRST, &[FIRST.into()]).unwrap();
    drop(active);

    store.sweep_at(age, now).unwrap();
    assert_eq!(store.restore(plan).unwrap().files, 1);
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");

    store.sweep_at(age, now).unwrap();
    assert!(store.resume(FIRST).unwrap().is_none());
    assert_eq!(fs::read_to_string(target).unwrap(), "original");
}

#[test]
fn preview_counts_lines_in_the_direction_of_restoration() {
    for (current, original, expected) in [
        ("", "restored", (1, 0)),
        ("added\nagain\n", "", (0, 2)),
        ("first\na\nb\nlast\n", "first\nb\na\nlast\n", (1, 1)),
        ("a\nx\na\n", "b\na\ny\na\n", (2, 1)),
        ("same\n", "same\n", (0, 0)),
    ] {
        assert_eq!(
            changed_lines(current.as_bytes(), original.as_bytes()),
            Some(expected)
        );
    }
    assert_eq!(changed_lines(&[0xff], b"text"), None);
}

#[tokio::test]
async fn restores_previous_edits_and_removes_files_created_at_the_checkpoint() {
    let (_fixture, store, cx) = fixture();
    let path = cx.cwd.join("script.sh");
    fs::write(&path, "before\n").unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o750)).unwrap();
    let first = store.begin(FIRST, None).unwrap();
    let parallel = store.resume(FIRST).unwrap().unwrap();
    with_checkpoint(Some(first), async {
        let edit = FileChange::edit(
            PermissionMode::WorkspaceWrite,
            |_| false,
            ProtectedPaths::default(),
        );
        let changed = edit
            .run(
                json!({"path":"script.sh","old":"before","new":"after"}),
                &cx,
            )
            .await;
        assert!(!changed.is_error, "{}", changed.content);
    })
    .await;
    with_checkpoint(Some(parallel), async {
        let created = write_tool()
            .run(json!({"path":"new.txt","content":"new"}), &cx)
            .await;
        assert!(!created.is_error, "{}", created.content);
    })
    .await;
    let reopened = store.clone();
    let plan = reopened.changes_since(FIRST, &[FIRST.into()]).unwrap();
    let restored = reopened.restore(plan).unwrap();
    assert_eq!((restored.files, restored.skipped), (2, 0));
    assert_eq!(fs::read_to_string(&path).unwrap(), "before\n");
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o750);
    assert!(!cx.cwd.join("new.txt").exists());
    assert_eq!(
        fs::metadata(FileCheckpoints::location(&store.directory, FIRST).unwrap())
            .unwrap()
            .mode()
            & 0o077,
        0
    );
}

#[tokio::test]
async fn a_later_prompt_reverts_external_edits_only_on_previously_tracked_files() {
    let (_fixture, store, cx) = fixture();
    let tracked = cx.cwd.join("tracked.txt");
    let untracked = cx.cwd.join("untracked.txt");
    fs::write(&tracked, "before").unwrap();
    fs::write(&untracked, "initial").unwrap();
    let first = store.begin(FIRST, None).unwrap();
    let result = with_checkpoint(
        Some(first),
        write_tool().run(
            json!({"path":"tracked.txt","content":"changed by Write"}),
            &cx,
        ),
    )
    .await;
    assert!(!result.is_error, "{}", result.content);
    store.begin(SECOND, Some(FIRST)).unwrap();
    fs::write(&tracked, "external change").unwrap();
    fs::write(&untracked, "independent edit").unwrap();
    let plan = store
        .changes_since(SECOND, &[FIRST.into(), SECOND.into()])
        .unwrap();
    let restored = store.restore(plan).unwrap();
    assert_eq!((restored.files, restored.skipped), (1, 0));
    assert_eq!(fs::read_to_string(tracked).unwrap(), "changed by Write");
    assert_eq!(fs::read_to_string(untracked).unwrap(), "independent edit");
}

#[tokio::test]
async fn skips_links_including_retargeted_parent_directories() {
    let (fixture, store, cx) = fixture();
    let outside = fixture.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let directory = cx.cwd.join("nested");
    fs::create_dir(&directory).unwrap();
    let victim = outside.join("unchanged.txt");
    fs::write(&victim, "outside").unwrap();
    let first = store.begin(FIRST, None).unwrap();
    with_checkpoint(Some(first), async {
        for path in ["soft", "hard", "nested/unchanged.txt"] {
            let result = write_tool()
                .run(json!({"path":path,"content":"generated"}), &cx)
                .await;
            assert!(!result.is_error, "{}", result.content);
        }
    })
    .await;
    fs::remove_file(cx.cwd.join("soft")).unwrap();
    symlink(&victim, cx.cwd.join("soft")).unwrap();
    fs::remove_file(cx.cwd.join("hard")).unwrap();
    fs::hard_link(&victim, cx.cwd.join("hard")).unwrap();
    fs::rename(&directory, cx.cwd.join("moved")).unwrap();
    symlink(&outside, &directory).unwrap();
    let plan = store.changes_since(FIRST, &[FIRST.into()]).unwrap();
    let restored = store.restore(plan).unwrap();
    assert_eq!((restored.files, restored.skipped), (0, 3));
    assert_eq!(fs::read_to_string(victim).unwrap(), "outside");
    assert!(
        fs::symlink_metadata(cx.cwd.join("soft"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(fs::metadata(cx.cwd.join("hard")).unwrap().nlink(), 2);
}

#[tokio::test]
async fn refuses_backups_for_protected_paths_and_failed_edits() {
    let (_fixture, mut store, cx) = fixture();
    store.protected = ProtectedPaths::new(&cx.cwd, &["protected.txt".to_owned()]);
    let first = store.begin(FIRST, None).unwrap();
    fs::write(cx.cwd.join("untouched.txt"), "original").unwrap();
    with_checkpoint(Some(first), async {
        let result = write_tool()
            .run(
                json!({"path":"protected.txt","content":"empty fixture data"}),
                &cx,
            )
            .await;
        assert!(!result.is_error, "{}", result.content);
        let edit = FileChange::edit(
            PermissionMode::WorkspaceWrite,
            |_| false,
            ProtectedPaths::default(),
        );
        let failed = edit
            .run(
                json!({"path":"untouched.txt","old":"missing","new":"new"}),
                &cx,
            )
            .await;
        assert!(failed.is_error);
    })
    .await;
    let plan = store.changes_since(FIRST, &[FIRST.into()]).unwrap();
    assert!(plan.is_empty());
    assert_eq!(
        fs::read_to_string(cx.cwd.join("untouched.txt")).unwrap(),
        "original"
    );
}
