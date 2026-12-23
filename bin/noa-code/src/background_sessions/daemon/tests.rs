use std::time::Instant;

use super::super::workers::bg_exit_handoff_disabled_value;
use super::clients::disconnected_for_too_long;
use super::*;

#[test]
fn bg_exit_handoff_disabled_blocks_keep_workers_on_supervisor_stop() {
    let mut request = Map::new();
    request.insert("keepWorkers".into(), Value::Bool(true));
    assert!(keep_workers_on_stop(&request, false));
    assert!(!keep_workers_on_stop(&request, true));
    assert!(bg_exit_handoff_disabled_value(Some("1")));
    assert!(bg_exit_handoff_disabled_value(Some("true")));
    assert!(!bg_exit_handoff_disabled_value(Some("0")));
    assert!(!bg_exit_handoff_disabled_value(None));

    request.insert("keepWorkers".into(), Value::Bool(false));
    assert!(!keep_workers_on_stop(&request, false));
}

#[test]
fn supervisor_reconnect_resets_the_worker_grace_period() {
    let now = Instant::now();
    let mut disconnected = None;
    assert!(!disconnected_for_too_long(&mut disconnected, now, false));
    let before_expiry = now + RECONNECT_WINDOW - MAINTENANCE_INTERVAL;
    assert!(!disconnected_for_too_long(
        &mut disconnected,
        before_expiry,
        false
    ));
    assert!(!disconnected_for_too_long(
        &mut disconnected,
        before_expiry,
        true
    ));
    let new_outage = now + RECONNECT_WINDOW;
    assert!(!disconnected_for_too_long(
        &mut disconnected,
        new_outage,
        false
    ));
    assert!(disconnected_for_too_long(
        &mut disconnected,
        new_outage + RECONNECT_WINDOW,
        false
    ));
}

#[test]
fn a_stopped_supervisor_lease_is_free_while_a_forked_child_still_holds_it() {
    let area = noa_code_tools::tempdir().unwrap();
    let directory = area.path().canonicalize().unwrap();
    let instance = Instance {
        directory: directory.join("daemon"),
        config: directory.clone(),
        configuration_file: None,
        log_file: None,
        foreground: false,
    };
    instance.prepare().unwrap();
    let generation = managed_sessions::random_session_id().unwrap();
    let lease = startup(&instance, &generation, false).unwrap();
    assert!(instance.running().unwrap());
    let child = crate::forked_child::ForkedChild::holding_descriptors();
    drop(lease);
    let running = instance.running();
    let relocked = FileLock::try_exclusive(open_lock(&instance.path("lease")).unwrap());
    assert!(child.release().unwrap().success());
    assert!(!running.unwrap());
    relocked.unwrap();
    drop(startup(&instance, &generation, false).unwrap());
}
