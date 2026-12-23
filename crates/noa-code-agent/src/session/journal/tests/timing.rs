use std::fs::File;
use std::path::Path;
use std::time::{Instant, UNIX_EPOCH};

use super::config;
use crate::{Session, session::journal::timing::session_time_path, session::journal::*};

#[test]
fn session_time_sidecars_map_back_to_their_transcript() {
    let transcript = Path::new("/work/sessions/first.jsonl");
    let sidecar = session_time_path(transcript);
    assert_eq!(
        sidecar,
        Path::new("/work/sessions/first.jsonl.duration.json")
    );
    assert_eq!(
        session_time_transcript(&sidecar).as_deref(),
        Some(transcript)
    );
    assert_eq!(session_time_transcript(transcript), None);
    assert_eq!(session_time_transcript(Path::new(".duration.json")), None);
}

#[test]
fn elapsed_session_time_accumulates_without_counting_the_gap_between_resumes() {
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("elapsed.jsonl");
    let mut journal = Session::create(&path, config(directory.path()))
        .unwrap()
        .into_journal();
    let modified = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    File::open(&path).unwrap().set_modified(modified).unwrap();
    assert_eq!(Session::read(&path).unwrap().context.session_duration_ms, 0);
    let started = Instant::now() + Duration::from_secs(60);
    let checkpoint = journal.begin_session_timing_at(started);
    assert!(
        checkpoint
            .record_at(started + Duration::from_millis(8_250))
            .unwrap()
    );
    assert!(
        checkpoint
            .record_at(started + Duration::from_secs(3))
            .unwrap()
    );
    drop(journal);
    assert!(!checkpoint.record().unwrap());

    let mut resumed = Session::open(&path).unwrap().into_journal();
    let resumed_at = started + Duration::from_secs(86_400);
    let checkpoint = resumed.begin_session_timing_at(resumed_at);
    assert_eq!(
        resumed.session_timer().unwrap().elapsed_at(resumed_at),
        8_250
    );
    assert!(
        checkpoint
            .record_at(resumed_at + Duration::from_millis(2_500))
            .unwrap()
    );
    drop(resumed);
    assert_eq!(
        Session::read(&path).unwrap().context.session_duration_ms,
        10_750
    );
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        modified
    );
    let fork = directory.path().join("fork.jsonl");
    drop(
        crate::session::SessionSource::open(&path)
            .unwrap()
            .fork(&fork)
            .unwrap(),
    );
    assert_eq!(
        Session::read(&fork).unwrap().context.session_duration_ms,
        10_750
    );
}

#[test]
fn a_replaced_transcript_does_not_inherit_the_previous_file_duration() {
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let mut journal = Session::create(&path, config(directory.path()))
        .unwrap()
        .into_journal();
    let started = Instant::now();
    let checkpoint = journal.begin_session_timing_at(started);
    assert!(
        checkpoint
            .record_at(started + Duration::from_secs(60))
            .unwrap()
    );
    drop(journal);
    assert_eq!(
        Session::read(&path).unwrap().context.session_duration_ms,
        60_000
    );

    std::fs::rename(&path, directory.path().join("other.jsonl")).unwrap();
    drop(Session::create(&path, config(directory.path())).unwrap());
    assert_eq!(Session::read(&path).unwrap().context.session_duration_ms, 0);
}

#[test]
fn elapsed_session_time_is_copied_and_later_checkpoints_follow_the_current_branch() {
    use std::time::Duration;

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("original.jsonl");
    let branch = directory.path().join("branch.jsonl");
    let mut journal = SessionJournal::default();
    let started = Instant::now() - Duration::from_secs(60);
    let checkpoint = journal.begin_session_timing_at(started);
    journal
        .save(&source, &config(directory.path()), &[])
        .unwrap();
    assert!(Session::read(&source).unwrap().context.session_duration_ms >= 60_000);

    let later = Instant::now() + Duration::from_secs(3_600);
    assert!(checkpoint.record_at(later).unwrap());
    let copied = Session::read(&source).unwrap().context.session_duration_ms;
    journal.branch(&branch, "Timed branch").unwrap();
    assert_eq!(
        Session::read(&branch).unwrap().context.session_duration_ms,
        copied
    );
    assert!(
        checkpoint
            .record_at(later + Duration::from_secs(2))
            .unwrap()
    );
    drop(journal);
    assert_eq!(
        Session::read(&source).unwrap().context.session_duration_ms,
        copied
    );
    assert_eq!(
        Session::read(&branch).unwrap().context.session_duration_ms,
        copied + 2_000
    );
}

#[test]
fn closing_the_journal_releases_its_lock_with_an_inherited_descriptor() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let journal = Session::create(&path, config(directory.path()))
        .unwrap()
        .into_journal();
    let Storage::File(file, _) = &journal.storage else {
        panic!("expected a file-backed journal");
    };
    let inherited = file.lock().file.try_clone().unwrap();
    assert!(Session::read(&path).unwrap().in_use);
    drop(journal);
    assert!(!Session::read(&path).unwrap().in_use);
    drop(inherited);
}
