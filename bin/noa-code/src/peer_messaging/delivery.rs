use std::io;
use std::path::Path;

use noa_code_core::Block;
use noa_code_tools::hooks::PeerSocket;
use serde_json::{Map, Value, json};

use super::inbox::{
    DroppedHolds, deliver_message_block, excess_holds, expired, has_delivery_failures,
    has_delivery_notices, idle_requests_need_attention, live, queue_message, queued, update_inbox,
    validate_message,
};
use super::peers::Peer;
use super::{
    DELIVERY_FAILURES, INBOX, Inbound, MAX_PENDING, Session, settings, unix_millis, unix_seconds,
};
use crate::managed_sessions;

impl Session {
    pub(crate) fn pending(&self) -> bool {
        let policy = self.refresh_policy();
        let deadline = self.review_duration(policy.inbound);
        let now = unix_millis();
        settings::read_object(&self.path.join(INBOX), &self.path).is_ok_and(|inbox| {
            has_delivery_notices(&inbox)
                || has_delivery_failures(&inbox)
                || idle_requests_need_attention(&inbox, policy, now / 1_000)
                || excess_holds(queued(&inbox), policy) > 0
                || queued(&inbox).iter().any(|item| {
                    policy.decision(item) != Inbound::Hold
                        || policy.held_attention(item, now, deadline, self.review.terminal)
                })
        }) || self
            .watches
            .lock()
            .expect("idle watches")
            .iter_mut()
            .any(|(id, watch)| self.idle_result(id, watch, unix_seconds()).is_some())
    }

    pub(super) fn report_expired(&self, source: &str) {
        let name = self.record.lock().expect("peer registration").name.clone();
        let _ = self.update_source_inbox(source, |inbox| {
            let notices = inbox
                .entry("delivery_notices")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(|| io::Error::other("Invalid peer inbox"))?;
            if notices.len() >= MAX_PENDING {
                notices.remove(0);
            }
            notices.push(json!(format!(
                "Your message to {name} expired before delivery."
            )));
            Ok(())
        });
    }

    pub(super) fn update_source_inbox(
        &self,
        source: &str,
        update: impl FnOnce(&mut Map<String, Value>) -> io::Result<()>,
    ) -> io::Result<()> {
        let Ok(source) = managed_sessions::parse_session_id(source) else {
            return Ok(());
        };
        let path = self.root.join(source);
        if settings::private_directory(&path)?.as_ref() != Some(&path) || !live(&path)? {
            return Ok(());
        }
        match update_inbox(&path, update) {
            Err(_) if matches!(live(&path), Ok(false)) => Ok(()),
            result => result,
        }
    }

    pub(super) fn report_inbox_displacements(&self, dropped: DroppedHolds) {
        self.report_displaced(
            self.socket_contact().as_deref().map(PeerSocket::path),
            &self.id,
            dropped,
        );
    }

    pub(super) fn report_displaced(&self, socket: Option<&Path>, id: &str, dropped: DroppedHolds) {
        if dropped.is_empty() {
            return;
        }
        let recipient = socket.map_or_else(
            || id.to_owned(),
            |path| format!("uds:{}", path.to_string_lossy()),
        );
        for (source, count) in dropped {
            let _ = self.update_source_inbox(&source, |inbox| {
                let failures = inbox
                    .entry(DELIVERY_FAILURES)
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or_else(|| io::Error::other("Invalid peer inbox"))?;
                if let Some(failure) = failures
                    .iter_mut()
                    .find(|entry| entry["recipient"] == recipient)
                {
                    let total = failure["count"]
                        .as_u64()
                        .unwrap_or_default()
                        .saturating_add(count);
                    failure["count"] = json!(total);
                } else {
                    if failures.len() >= MAX_PENDING {
                        failures.remove(0);
                    }
                    failures.push(json!({"recipient": recipient, "count":count}));
                }
                Ok(())
            });
        }
    }

    pub(super) fn take_delivery_failures(&self) -> io::Result<Vec<String>> {
        let inbox = settings::read_object(&self.path.join(INBOX), &self.path)?;
        if !has_delivery_failures(&inbox) {
            return Ok(Vec::new());
        }
        update_inbox(&self.path, |inbox| {
            let Some(Value::Array(failures)) = inbox.remove(DELIVERY_FAILURES) else {
                return Ok(Vec::new());
            };
            Ok(failures
                .into_iter()
                .filter_map(|entry| {
                    let recipient = entry["recipient"].as_str()?;
                    let count = entry["count"].as_u64()?;
                    let message = if count == 1 {
                        format!("Peer message to {recipient} was dropped")
                    } else {
                        format!("{count} peer messages to {recipient} were dropped")
                    };
                    Some(format!("{message} because its inbox was full."))
                })
                .collect())
        })
    }

    pub(crate) fn take(&self, limit: usize) -> Vec<Block> {
        if limit == 0 {
            return Vec::new();
        }
        let policy = self.refresh_policy();
        let deadline = self.review_duration(policy.inbound);
        let now = unix_millis();
        if !settings::read_object(&self.path.join(INBOX), &self.path).is_ok_and(|inbox| {
            queued(&inbox)
                .iter()
                .any(|item| !expired(item, now, deadline) && policy.decision(item) != Inbound::Hold)
        }) {
            return Vec::new();
        }
        update_inbox(&self.path, |inbox| {
            let mut accepted = Vec::new();
            if let Some(Value::Array(messages)) = inbox.get_mut("messages") {
                let messages = std::mem::take(messages);
                let mut remaining = Vec::with_capacity(messages.len());
                for item in messages {
                    if expired(&item, now, deadline) {
                        remaining.push(item);
                        continue;
                    }
                    match policy.decision(&item) {
                        Inbound::Hold => remaining.push(item),
                        Inbound::Refuse => {}
                        Inbound::Accept if accepted.len() >= limit => remaining.push(item),
                        Inbound::Accept => {
                            accepted.extend(deliver_message_block(&self.path, inbox, &item)?);
                        }
                    }
                }
                inbox.insert("messages".into(), Value::Array(remaining));
            }
            Ok(accepted)
        })
        .unwrap_or_default()
    }

    pub(super) fn receive_frame(&self, frame: Value, own_child: bool) -> io::Result<()> {
        if frame["type"] != "user" || frame["message"]["role"] != "user" {
            return Err(io::Error::other("Expected a plain user message"));
        }
        let text = frame["message"]["content"]
            .as_str()
            .ok_or_else(|| io::Error::other("Expected message text"))?;
        let policy = self.refresh_policy();
        if policy.inbound != Some(Inbound::Refuse) {
            validate_message(text)?;
            let dropped = update_inbox(&self.path, |inbox| {
                queue_message(
                    inbox,
                    "local process",
                    "",
                    (false, own_child),
                    text,
                    policy,
                    None,
                )
            })?;
            self.report_inbox_displacements(dropped);
        }
        Ok(())
    }

    pub(super) fn deliver(&self, peer: &Peer, text: &str) -> io::Result<Inbound> {
        validate_message(text)?;
        if !live(&peer.path)? {
            return Err(io::Error::other("The receiving session has exited"));
        }
        let active = self.refresh_policy().bypass;
        let decision = peer.policy.for_sender(active, false);
        if decision != Inbound::Refuse {
            let sender = self.record.lock().expect("peer registration").name.clone();
            let dropped = update_inbox(&peer.path, |inbox| {
                queue_message(
                    inbox,
                    &sender,
                    &self.id,
                    (active, false),
                    text,
                    peer.policy,
                    None,
                )
            })?;
            self.report_displaced(peer.socket.as_deref(), &peer.id, dropped);
        }
        Ok(decision)
    }
}
