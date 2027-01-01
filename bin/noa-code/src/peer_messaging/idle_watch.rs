use std::collections::BTreeMap;
use std::io;

use noa_code_core::{Block, StopReason};
use serde_json::{Map, Value, json};

use super::inbox::{
    DroppedHolds, idle_request_expired, idle_requests, idle_requests_need_attention, live,
    queue_message, queued, update_inbox, validate_message,
};
use super::message_text::{one_line_status, peer_context};
use super::peers::Peer;
use super::{
    DELIVERY_FAILURE_PREFIX, DeliveryPolicy, IDLE_WATCH_OUTCOMES, INBOX, INBOX_LOCK, Inbound,
    MAX_PENDING, RECORD, REFUSED_IDLE_WATCHES, Session, WATCH_LIFETIME, unix_seconds,
};
use crate::{managed_sessions, settings};

pub(super) struct IdleWatch {
    pub(super) peer_id: String,
    pub(super) name: String,
    pub(super) decision: Inbound,
    pub(super) bypass: bool,
    pub(super) requester_bypass: bool,
    pub(super) deadline: u64,
}

pub(super) enum IdleResult {
    Idle {
        held: bool,
        bypass: bool,
        completed: Option<CompletedTurn>,
    },
    Exited {
        held: bool,
        bypass: bool,
    },
    Expired,
}

#[derive(Debug)]
pub(crate) enum PeerNotice {
    HeldIdle(String),
    Display(String),
}

#[derive(Clone)]
pub(super) struct CompletedTurn {
    pub(super) finished_at: u64,
    pub(super) status: Option<String>,
}

impl Session {
    pub(crate) fn take_peer_notices(&self) -> (Vec<Block>, Vec<PeerNotice>) {
        let policy = self.refresh_policy();
        let now = unix_seconds();
        let mut context = Vec::new();
        let mut notices = Vec::new();
        match self.take_delivery_failures() {
            Ok(failures) => {
                context.extend(failures.iter().map(|failure| {
                    Block::ModelContext(format!(
                        "{DELIVERY_FAILURE_PREFIX}\n{}\nDo not resend these messages immediately. Include any still-relevant information in one later message.\n</peer-delivery-failure>",
                        noa_code_core::markup::escape_attribute(failure),
                    ))
                }));
                notices.extend(failures.into_iter().map(PeerNotice::Display));
            }
            Err(error) => notices.push(PeerNotice::Display(format!(
                "Cannot read peer delivery failures: {error}"
            ))),
        }
        let mut watches = self.watches.lock().expect("idle watches");
        let count = watches.len();
        watches.retain(|id, watch| {
            let Some(result) = self.idle_result(id, watch, now) else {
                return true;
            };
            let (description, held, bypass, completed) = match result {
                IdleResult::Idle {
                    held,
                    bypass,
                    completed,
                } => ("is idle.", held, bypass, completed),
                IdleResult::Exited { held, bypass } => ("exited.", held, bypass, None),
                IdleResult::Expired => (
                    "did not acknowledge the idle notification within 12 hours.",
                    false,
                    policy.bypass,
                    None,
                ),
            };
            let inbound = Inbound::decision(policy.inbound, policy.bypass, bypass);
            let mut text = format!("{} {description}", watch.name);
            if let Some(completed) = completed {
                let time = crate::wall_clock::utc_time(completed.finished_at);
                text.push_str(&format!(" Last turn finished at {time}."));
                if inbound == Inbound::Accept
                    && !held
                    && let Some(status) = completed.status
                {
                    text.push_str(&format!(" Status: {status}"));
                }
            }
            match inbound {
                Inbound::Accept if !held => {
                    context.push(peer_context(&watch.name, &watch.peer_id, &text))
                }
                Inbound::Accept | Inbound::Hold => notices.push(PeerNotice::HeldIdle(text)),
                Inbound::Refuse => {}
            }
            self.forget_watch(id, watch);
            false
        });
        if watches.len() < count {
            self.prune_idle_watch_outcomes(&watches);
        }
        (context, notices)
    }

    fn prune_idle_watch_outcomes(&self, watches: &BTreeMap<String, IdleWatch>) {
        let obsolete = |inbox: &Map<String, Value>| {
            inbox
                .get(IDLE_WATCH_OUTCOMES)
                .and_then(Value::as_object)
                .is_some_and(|outcomes| outcomes.keys().any(|id| !watches.contains_key(id)))
        };
        if !settings::read_object(&self.path.join(INBOX), &self.path)
            .is_ok_and(|inbox| obsolete(&inbox))
        {
            return;
        }
        let _ = update_inbox(&self.path, |inbox| {
            if let Some(Value::Object(outcomes)) = inbox.get_mut(IDLE_WATCH_OUTCOMES) {
                outcomes.retain(|id, _| watches.contains_key(id));
                if outcomes.is_empty() {
                    inbox.remove(IDLE_WATCH_OUTCOMES);
                }
            }
            Ok(())
        });
    }

    pub(crate) fn record_turn_result(&self, stop: &StopReason, text: &str) {
        *self
            .completed_turn
            .lock()
            .expect("last completed peer turn") =
            (*stop == StopReason::EndTurn).then(|| CompletedTurn {
                finished_at: unix_seconds(),
                status: one_line_status(text),
            });
    }

    pub(super) fn forget_watch(&self, id: &str, watch: &IdleWatch) {
        let path = self.root.join(&watch.peer_id);
        if watch.decision != Inbound::Refuse && live(&path).is_ok_and(|live| live) {
            let _ = update_inbox(&path, |inbox| {
                if let Some(Value::Object(requests)) = inbox.get_mut("idle_requests") {
                    requests.remove(id);
                }
                Ok(())
            });
        }
    }

    pub(crate) fn announce_idle(&self) -> Vec<String> {
        let now = unix_seconds();
        let policy = self.refresh_policy();
        if policy.inbound == Some(Inbound::Refuse) {
            let _ = self.settle_idle_watches(policy, now);
            return Vec::new();
        }
        let waiting = |inbox: &Map<String, Value>| {
            idle_requests_need_attention(inbox, policy, now)
                && !queued(inbox)
                    .iter()
                    .any(|item| policy.decision(item) == Inbound::Accept)
        };
        if !settings::read_object(&self.path.join(INBOX), &self.path)
            .is_ok_and(|inbox| waiting(&inbox))
        {
            return Vec::new();
        }
        let completed = self
            .completed_turn
            .lock()
            .expect("last completed peer turn")
            .clone();
        update_inbox(&self.path, |inbox| {
            let mut notices = Vec::new();
            if waiting(inbox)
                && let Some(Value::Object(requests)) = inbox.get_mut("idle_requests")
            {
                requests.retain(|_, request| {
                    if idle_request_expired(request, now) {
                        return false;
                    }
                    if request["ready"].is_null()
                        && let Some(sender) = request["sender"].as_str()
                    {
                        if request["awaiting_message"] == true {
                            return true;
                        }
                        let decision = policy.decision(request);
                        notices.push(format!("{sender} requested an idle notification."));
                        let mut ready =
                            json!({"held": decision == Inbound::Hold, "bypass": policy.bypass});
                        if let Some(completed) = &completed {
                            ready["finished_at"] = json!(completed.finished_at);
                            if decision == Inbound::Accept
                                && let Some(status) = &completed.status
                                && self.watcher_accepts_status(request, policy.bypass)
                            {
                                ready["status"] = json!(status);
                            }
                        }
                        request["ready"] = ready;
                    }
                    true
                });
            }
            Ok(notices)
        })
        .unwrap_or_default()
    }

    pub(super) fn settle_idle_watches(&self, policy: DeliveryPolicy, now: u64) -> io::Result<()> {
        let inbox = {
            let _lock = settings::lock_personal_file(&self.path.join(INBOX_LOCK))?;
            settings::read_object(&self.path.join(INBOX), &self.path)?
        };
        let Some(requests) = idle_requests(&inbox).filter(|requests| !requests.is_empty()) else {
            return Ok(());
        };
        for (id, request) in requests {
            if let Some(source) = request["address"].as_str()
                && let Some(deadline) = request["deadline"]
                    .as_u64()
                    .filter(|deadline| *deadline > now)
            {
                let decision = policy.decision(request);
                self.update_source_inbox(source, |inbox| {
                    let outcomes = inbox
                        .entry(IDLE_WATCH_OUTCOMES)
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .ok_or_else(|| io::Error::other("Invalid peer inbox"))?;
                    outcomes.retain(|_, outcome| !idle_request_expired(outcome, now));
                    outcomes.insert(
                        id.clone(),
                        json!({"deadline":deadline, "inbound":decision.label(), "bypass":policy.bypass}),
                    );
                    Ok(())
                })?;
            }
        }
        update_inbox(&self.path, |inbox| {
            if let Some(Value::Object(pending)) = inbox.get_mut("idle_requests") {
                pending.retain(|id, _| !requests.contains_key(id));
            }
            Ok(())
        })
    }

    fn watcher_accepts_status(&self, request: &Value, bypass: bool) -> bool {
        let Some(id) = request["address"]
            .as_str()
            .and_then(|id| managed_sessions::parse_session_id(id).ok())
        else {
            return false;
        };
        let path = self.root.join(id);
        settings::private_directory(&path).is_ok_and(|directory| directory.as_ref() == Some(&path))
            && settings::read_object(&path.join(RECORD), &path).is_ok_and(|record| {
                DeliveryPolicy::from_record(&record).for_sender(bypass, false) == Inbound::Accept
            })
    }

    pub(super) fn idle_result(
        &self,
        id: &str,
        watch: &mut IdleWatch,
        now: u64,
    ) -> Option<IdleResult> {
        if watch.deadline <= now {
            return Some(IdleResult::Expired);
        }
        if watch.decision == Inbound::Refuse {
            return None;
        }
        let path = self.root.join(&watch.peer_id);
        let peer_inbox = settings::read_object(&path.join(INBOX), &path).ok();
        let ready = peer_inbox
            .as_ref()
            .and_then(idle_requests)
            .and_then(|requests| requests.get(id))
            .map(|request| &request["ready"])
            .filter(|ready| ready.is_object());
        if ready.is_none() && !matches!(live(&path), Ok(false)) {
            return None;
        }
        let peer_policy = settings::read_object(&path.join(RECORD), &path)
            .ok()
            .filter(|record| !record.is_empty())
            .map(|record| DeliveryPolicy::from_record(&record));
        let inbox = settings::read_object(&self.path.join(INBOX), &self.path).ok()?;
        let outcome = inbox
            .get(IDLE_WATCH_OUTCOMES)
            .and_then(|outcomes| outcomes.get(id))
            .unwrap_or(&Value::Null);
        let decision = Inbound::parse(&outcome["inbound"])
            .or_else(|| peer_policy.map(|policy| policy.for_sender(watch.requester_bypass, false)))
            .unwrap_or(watch.decision);
        if decision == Inbound::Refuse
            || inbox
                .get(REFUSED_IDLE_WATCHES)
                .and_then(|refused| refused.get(id))
                .is_some()
        {
            watch.decision = Inbound::Refuse;
            return None;
        }
        let held = decision == Inbound::Hold;
        let bypass = outcome["bypass"]
            .as_bool()
            .or_else(|| peer_policy.map(|policy| policy.bypass));
        Some(match ready {
            Some(ready) => IdleResult::Idle {
                held: held || ready["held"] == true,
                bypass: bypass.unwrap_or(ready["bypass"] == true),
                completed: ready["finished_at"]
                    .as_u64()
                    .map(|finished_at| CompletedTurn {
                        finished_at,
                        status: ready["status"].as_str().and_then(one_line_status),
                    }),
            },
            None => IdleResult::Exited {
                held,
                bypass: bypass.unwrap_or(watch.bypass),
            },
        })
    }

    pub(super) fn watch_idle(&self, peer: &Peer, text: Option<&str>) -> io::Result<()> {
        if let Some(text) = text {
            validate_message(text)?;
        }
        let policy = self.refresh_policy();
        if policy.inbound == Some(Inbound::Refuse) {
            return Err(io::Error::other("This session refuses idle notifications."));
        }
        let active = policy.bypass;
        let decision = peer.policy.for_sender(active, false);
        let id = managed_sessions::random_session_id()?;
        let now = unix_seconds();
        let deadline = now + WATCH_LIFETIME;
        let mut watches = self.watches.lock().expect("idle watches");
        if watches.len() >= MAX_PENDING {
            return Err(io::Error::other(
                "This session is already watching too many sessions.",
            ));
        }
        let dropped = if decision != Inbound::Refuse {
            let sender = self.record.lock().expect("peer registration").name.clone();
            update_inbox(&peer.path, |inbox| {
                let record = settings::read_object(&peer.path.join(RECORD), &peer.path)?;
                if record.get("exiting") == Some(&Value::Bool(true)) {
                    return Err(io::Error::other("The receiving session has exited"));
                }
                if DeliveryPolicy::from_record(&record).inbound == Some(Inbound::Refuse) {
                    return Ok(None);
                }
                let requests = inbox
                    .entry("idle_requests")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or_else(|| io::Error::other("Invalid peer inbox"))?;
                requests.retain(|_, request| !idle_request_expired(request, now));
                if requests.len() >= MAX_PENDING {
                    return Err(io::Error::other(
                        "The receiving session has too many idle notification requests.",
                    ));
                }
                requests.insert(
                    id.clone(),
                    json!({
                        "sender":sender, "address":self.id, "bypass":active, "deadline":deadline,
                        "awaiting_message":text.is_some(),
                    }),
                );
                let dropped = if let Some(text) = text {
                    queue_message(
                        inbox,
                        &sender,
                        &self.id,
                        (active, false),
                        text,
                        peer.policy,
                        Some(&id),
                    )?
                } else {
                    DroppedHolds::new()
                };
                Ok(Some(dropped))
            })?
        } else {
            None
        };
        watches.insert(
            id,
            IdleWatch {
                peer_id: peer.id.clone(),
                name: peer.name.clone(),
                decision: if dropped.is_some() {
                    decision
                } else {
                    Inbound::Refuse
                },
                bypass: peer.policy.bypass,
                requester_bypass: active,
                deadline,
            },
        );
        drop(watches);
        self.report_displaced(
            peer.socket.as_deref(),
            &peer.id,
            dropped.unwrap_or_default(),
        );
        Ok(())
    }
}
