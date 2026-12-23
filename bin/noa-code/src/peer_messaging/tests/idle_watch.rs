use super::*;

#[tokio::test]
async fn attached_idle_watch_waits_for_message_delivery_and_completes_once() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let worker = open(dir.path(), "worker", Some(Inbound::Accept));
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher
        .watch_idle(&peer, Some("Finish the report."))
        .unwrap();

    assert!(worker.announce_idle().is_empty());
    assert!(!watcher.pending());
    assert_eq!(worker.take(MAX_ACCEPTED).len(), 1);
    assert!(!watcher.pending());
    assert_eq!(
        worker.announce_idle(),
        ["watcher requested an idle notification."]
    );
    let (contexts, notices) = watcher.take_peer_notices();
    assert!(notices.is_empty());
    let [Block::ModelContext(context)] = contexts.as_slice() else {
        panic!("Expected one idle notification as context");
    };
    assert!(context.contains("worker is idle."));
    assert!(!watcher.pending());
    assert!(worker.announce_idle().is_empty());
    assert!(watcher.take_peer_notices().0.is_empty());
}

#[tokio::test]
async fn a_held_message_delays_only_its_own_idle_watch() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let worker = open(dir.path(), "worker", Some(Inbound::Hold));
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher
        .watch_idle(&peer, Some("Pending approval."))
        .unwrap();

    assert_eq!(worker.held_activity(false).unwrap().0.len(), 1);
    assert!(
        worker.announce_idle().is_empty(),
        "The attached message is still held"
    );
    assert!(!worker.pending());
    assert!(!watcher.pending());

    watcher.watch_idle(&peer, None).unwrap();
    assert!(worker.pending());
    assert_eq!(worker.announce_idle().len(), 1);
    let (contexts, notices) = watcher.take_peer_notices();
    assert!(contexts.is_empty());
    assert_eq!(notices.len(), 1);
    assert!(worker.announce_idle().is_empty());
    assert!(!worker.pending());
    assert!(!watcher.pending());
    assert!(worker.take(MAX_ACCEPTED).is_empty());
}

#[tokio::test]
async fn approving_one_held_message_releases_only_its_idle_watch() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let worker = open_with_review(dir.path(), "worker", None, true);
    worker
        .rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher
        .watch_idle(&peer, Some("Discard this work."))
        .unwrap();
    watcher
        .watch_idle(&peer, Some("Finish this work."))
        .unwrap();

    let denied = worker.held_activity(true).unwrap().1.unwrap();
    assert!(
        worker
            .resolve_held(&denied.id, Some(false))
            .unwrap()
            .is_none()
    );
    assert!(
        worker.announce_idle().is_empty(),
        "Denied and held messages were not delivered"
    );
    assert!(!watcher.pending());

    let allowed = worker.held_activity(true).unwrap().1.unwrap();
    let block = worker.resolve_held(&allowed.id, Some(true)).unwrap();
    let Some(Block::ModelContext(text)) = block else {
        panic!("Expected the approved message as context");
    };
    assert!(text.contains("Finish this work."));
    assert!(!watcher.pending());
    worker.record_turn_result(&StopReason::EndTurn, "Work complete.");
    assert_eq!(worker.announce_idle().len(), 1);
    let (contexts, notices) = watcher.take_peer_notices();
    assert!(contexts.is_empty());
    let [PeerNotice::HeldIdle(notice)] = notices.as_slice() else {
        panic!("Expected the idle notice for the approved message");
    };
    assert!(notice.starts_with("worker is idle. Last turn finished at "));
    assert!(!notice.contains("Work complete."));
    assert!(!worker.pending());
    assert!(!watcher.pending());
}

#[tokio::test]
async fn a_hold_on_either_side_keeps_the_time_and_omits_the_status() {
    for (watcher_inbound, worker_inbound) in [
        (Inbound::Accept, Inbound::Hold),
        (Inbound::Hold, Inbound::Accept),
    ] {
        let dir = noa_code_tools::tempdir().unwrap();
        let watcher = open(dir.path(), "watcher", Some(watcher_inbound));
        let worker = open(dir.path(), "worker", Some(worker_inbound));
        worker.record_turn_result(&StopReason::EndTurn, "Only the worker can see this detail.");
        let peer = watcher.peers().unwrap().pop().unwrap();
        watcher.watch_idle(&peer, None).unwrap();
        assert_eq!(worker.announce_idle().len(), 1);
        let inbox = settings::read_object(&worker.path.join(INBOX), &worker.path).unwrap();
        let request = idle_requests(&inbox).unwrap().values().next().unwrap();
        assert!(request["ready"]["finished_at"].is_u64());
        assert!(request["ready"].get("status").is_none());
        let (contexts, notices) = watcher.take_peer_notices();
        assert!(contexts.is_empty());
        let [PeerNotice::HeldIdle(notice)] = notices.as_slice() else {
            panic!("Expected a visible held notice, got {notices:?}");
        };
        assert!(notice.starts_with("worker is idle. Last turn finished at "));
        assert!(!notice.contains("Only the worker"));
        assert!(!watcher.pending());
    }
}

#[tokio::test]
async fn a_later_hold_on_the_watcher_removes_the_status_before_display() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let worker = open(dir.path(), "worker", Some(Inbound::Accept));
    worker.record_turn_result(&StopReason::EndTurn, "Status initially approved.");
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher.watch_idle(&peer, None).unwrap();
    assert_eq!(worker.announce_idle().len(), 1);
    let inbox = settings::read_object(&worker.path.join(INBOX), &worker.path).unwrap();
    let request = idle_requests(&inbox).unwrap().values().next().unwrap();
    assert_eq!(request["ready"]["status"], "Status initially approved.");
    watcher
        .rules
        .set_mode(Some(ClaudePermissionMode::BypassPermissions))
        .unwrap();
    let (contexts, notices) = watcher.take_peer_notices();
    assert!(contexts.is_empty());
    let [PeerNotice::HeldIdle(notice)] = notices.as_slice() else {
        panic!("Expected a visible held notice, got {notices:?}");
    };
    assert!(notice.starts_with("worker is idle. Last turn finished at "));
    assert!(!notice.contains("Status initially approved."));
}

fn configurable_worker(root: &Path) -> (Arc<Session>, settings::Settings, PathBuf) {
    let user = root.join("worker-config");
    let settings = settings::Settings::load_with_managed(
        root,
        Some(&user),
        noa_code_agent::InstructionSources::ALL,
        None,
        &root.join("policy"),
    )
    .unwrap();
    let worker = Session::start_at(
        &root.join("peers"),
        root,
        Some("worker"),
        Arc::new(PermissionRules::default()),
        false,
        settings.config_files(),
        DeliveryReview {
            terminal: false,
            expires: true,
        },
    )
    .unwrap();
    (worker, settings, user)
}

#[tokio::test]
async fn a_refused_pending_watch_expires_even_when_the_worker_exits() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let (worker, settings, user) = configurable_worker(dir.path());
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher.watch_idle(&peer, None).unwrap();
    settings
        .save_cross_session_inbound(&user, Inbound::Refuse)
        .unwrap();
    assert!(worker.announce_idle().is_empty());
    drop(worker);

    assert!(
        !watcher.pending(),
        "The refusing worker's exit should remain silent"
    );
    watcher
        .watches
        .lock()
        .unwrap()
        .values_mut()
        .next()
        .unwrap()
        .deadline = 0;
    let (contexts, notices) = watcher.take_peer_notices();
    assert!(notices.is_empty());
    let [Block::ModelContext(expired)] = contexts.as_slice() else {
        panic!("Expected the watch to expire unanswered");
    };
    assert!(expired.contains("worker did not acknowledge"));
}

#[tokio::test]
async fn the_workers_refusal_before_exit_cancels_an_unread_idle_notice() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let (worker, settings, user) = configurable_worker(dir.path());
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher.watch_idle(&peer, None).unwrap();
    assert_eq!(worker.announce_idle().len(), 1);
    settings
        .save_cross_session_inbound(&user, Inbound::Refuse)
        .unwrap();
    drop(worker);

    let (contexts, notices) = watcher.take_peer_notices();
    assert!(
        contexts.is_empty() && notices.is_empty(),
        "A refused watch must stay silent"
    );
}

#[tokio::test]
async fn holding_notifications_at_exit_keeps_the_notice_out_of_model_context() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let (worker, settings, user) = configurable_worker(dir.path());
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher.watch_idle(&peer, None).unwrap();
    settings
        .save_cross_session_inbound(&user, Inbound::Hold)
        .unwrap();
    drop(worker);

    let (contexts, notices) = watcher.take_peer_notices();
    assert!(
        contexts.is_empty(),
        "A held exit must stay out of model context"
    );
    let [PeerNotice::HeldIdle(notice)] = notices.as_slice() else {
        panic!("Expected one exit notice in the transcript");
    };
    assert_eq!(notice, "worker exited.");
    assert!(!watcher.pending());
}

#[tokio::test]
async fn accepting_notifications_before_exit_delivers_the_notice_to_the_model() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let (worker, settings, user) = configurable_worker(dir.path());
    settings
        .save_cross_session_inbound(&user, Inbound::Hold)
        .unwrap();
    assert!(!worker.pending());
    let peer = watcher.peers().unwrap().pop().unwrap();
    watcher.watch_idle(&peer, None).unwrap();
    settings
        .save_cross_session_inbound(&user, Inbound::Accept)
        .unwrap();
    drop(worker);

    let (contexts, notices) = watcher.take_peer_notices();
    assert!(
        notices.is_empty(),
        "An accepted exit should reach the model"
    );
    let [Block::ModelContext(context)] = contexts.as_slice() else {
        panic!("Expected the exit as model context");
    };
    assert!(context.contains("worker exited."));
    assert!(!watcher.pending());
    let inbox = settings::read_object(&watcher.path.join(INBOX), &watcher.path).unwrap();
    assert!(inbox.get(IDLE_WATCH_OUTCOMES).is_none());
}

#[tokio::test]
async fn an_exited_peer_notifies_its_watcher_and_a_refusing_peer_expires() {
    let dir = noa_code_tools::tempdir().unwrap();
    let watcher = open(dir.path(), "watcher", None);
    let worker = open(dir.path(), "worker", None);
    let refuse = open(dir.path(), "refuse", Some(Inbound::Refuse));
    let peers = watcher.peers().unwrap();
    watcher.watch_idle(&peers[0], None).unwrap();
    watcher.watch_idle(&peers[1], None).unwrap();
    assert!(!refuse.path.join(INBOX).exists());
    drop(worker);
    drop(refuse);
    let (contexts, _) = watcher.take_peer_notices();
    let [Block::ModelContext(exit)] = contexts.as_slice() else {
        panic!("Expected only the exit notification from worker");
    };
    assert!(exit.contains("worker exited."));
    assert!(!watcher.pending());
    watcher
        .watches
        .lock()
        .unwrap()
        .values_mut()
        .next()
        .unwrap()
        .deadline = 0;
    let (contexts, _) = watcher.take_peer_notices();
    let [Block::ModelContext(expired)] = contexts.as_slice() else {
        panic!("Expected the refusal to appear only as an expired watch");
    };
    assert!(expired.contains("refuse did not acknowledge"));
    assert!(!watcher.pending());
}
