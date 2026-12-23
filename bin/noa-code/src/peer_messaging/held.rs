use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_core::Block;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::inbox::{
    DroppedHolds, deliver_message_block, drop_oldest_holds, excess_holds, expired,
    has_delivery_notices, queued, remaining, update_inbox,
};
use super::message_text::peer_preview;
use super::{ATTACHED_INBOX, ATTACHED_REVIEW, INBOX, Inbound, Session, unix_millis};
use crate::{background_sessions, managed_sessions, mcp, settings};

pub(crate) struct HeldMessage {
    pub(crate) id: String,
    pub(crate) preview: String,
    pub(crate) deadline: Option<tokio::time::Instant>,
    sender_bypass: bool,
}

impl HeldMessage {
    pub(super) fn new(item: &Value, deadline: Option<tokio::time::Instant>) -> Option<Self> {
        let sender = item["sender"].as_str().unwrap_or("another session");
        let preview = item["preview"].as_str().map_or_else(
            || peer_preview(item["text"].as_str().unwrap_or_default()),
            str::to_owned,
        );
        Some(Self {
            id: item["id"].as_str()?.to_owned(),
            preview: format!("Message from {sender}: {preview}"),
            sender_bypass: item["bypass"] == true,
            deadline,
        })
    }
}

pub(crate) struct AttachedReviews(JoinHandle<()>);

impl AttachedReviews {
    pub(crate) fn start(session: Arc<Session>, input: PathBuf, host: mcp::sdk::Host) -> Self {
        Self(tokio::spawn(async move {
            if let Err(error) = session.review_in_background(&input, &host).await {
                eprintln!("Cannot manage peer message approvals: {error}");
            }
        }))
    }
}

impl Drop for AttachedReviews {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Session {
    pub(crate) fn held_activity(
        &self,
        review: bool,
    ) -> io::Result<(Vec<String>, Option<HeldMessage>)> {
        let policy = self.refresh_policy();
        let now = unix_millis();
        let deadline = self.review_duration(policy.inbound);
        let review = review && self.review.terminal;
        let inbox = settings::read_object(&self.path.join(INBOX), &self.path)?;
        if !has_delivery_notices(&inbox)
            && excess_holds(queued(&inbox), policy) == 0
            && !queued(&inbox)
                .iter()
                .any(|item| policy.held_attention(item, now, deadline, review))
        {
            return Ok((Vec::new(), None));
        }

        let (notices, held, sources, dropped) = update_inbox(&self.path, |inbox| {
            let mut notices = match inbox.remove("delivery_notices") {
                Some(Value::Array(entries)) => entries
                    .into_iter()
                    .filter_map(|entry| entry.as_str().map(str::to_owned))
                    .collect(),
                _ => Vec::new(),
            };
            let mut held = None;
            let mut sources = Vec::new();
            let mut dropped = DroppedHolds::new();
            if let Some(Value::Array(messages)) = inbox.get_mut("messages") {
                messages.retain(|item| {
                    if expired(item, now, deadline) {
                        let sender = item["sender"].as_str().unwrap_or("another session");
                        notices.push(format!("Peer message from {sender} expired."));
                        sources.extend(item["address"].as_str().map(str::to_owned));
                        false
                    } else {
                        true
                    }
                });
                dropped = drop_oldest_holds(messages, policy);
                for item in messages
                    .iter_mut()
                    .filter(|item| policy.decision(item) == Inbound::Hold)
                {
                    if policy.inbound == Some(Inbound::Hold) {
                        if item["hold_noticed"] != true {
                            let sender = item["sender"].as_str().unwrap_or("another session");
                            notices.push(format!(
                                "Message from {sender} held by this session's inbound policy."
                            ));
                            item["hold_noticed"] = Value::Bool(true);
                        }
                        item["held_since_ms"] = Value::Null;
                        continue;
                    }
                    if item["held_since_ms"].is_null() {
                        item["held_since_ms"] = json!(now);
                    }
                    if review && held.is_none() {
                        if item["id"].as_str().is_none() {
                            item["id"] = json!(managed_sessions::random_session_id()?);
                        }
                        held = HeldMessage::new(
                            item,
                            remaining(item, now, deadline)
                                .map(|time| tokio::time::Instant::now() + time),
                        );
                    }
                }
            }
            Ok((notices, held, sources, dropped))
        })?;
        for source in sources {
            self.report_expired(&source);
        }
        self.report_inbox_displacements(dropped);
        Ok((notices, held))
    }

    pub(crate) async fn wait_for_review_change(&self, held: &HeldMessage) {
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        loop {
            ticks.tick().await;
            let policy = self.refresh_policy();
            if policy.inbound.is_some()
                || policy.bypass == held.sender_bypass
                || settings::read_object(&self.path.join(INBOX), &self.path)
                    .is_ok_and(|inbox| !queued(&inbox).iter().any(|item| item["id"] == held.id))
            {
                return;
            }
        }
    }

    pub(crate) fn has_held_messages(&self) -> bool {
        let policy = self.current_policy();
        settings::read_object(&self.path.join(INBOX), &self.path).is_ok_and(|inbox| {
            queued(&inbox)
                .iter()
                .any(|item| policy.decision(item) == Inbound::Hold)
        })
    }

    fn next_attached_review(&self) -> io::Result<Option<HeldMessage>> {
        let policy = self.refresh_policy();
        if policy.inbound.is_some() {
            return Ok(None);
        }
        let inbox = settings::read_object(&self.path.join(INBOX), &self.path)?;
        Ok(queued(&inbox)
            .iter()
            .filter(|item| policy.decision(item) == Inbound::Hold)
            .find_map(|item| HeldMessage::new(item, None)))
    }

    async fn review_in_background(&self, input: &Path, host: &mcp::sdk::Host) -> io::Result<()> {
        let run = input.parent().expect("background run directory");
        let registry = self.root.file_name().and_then(|name| name.to_str());
        let record = json!({"registry":registry, "session_id":self.id});
        if let Err(error) = settings::replace_object(
            &run.join(ATTACHED_INBOX),
            record.as_object().expect("background peer inbox record"),
        ) {
            eprintln!("Cannot publish the pending peer inbox: {error}");
        }
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        loop {
            ticks.tick().await;
            let Some(attachment) = background_sessions::attachment_started(input)? else {
                continue;
            };
            let Some(held) = self.next_attached_review()? else {
                continue;
            };
            let display_id = managed_sessions::random_session_id()?;
            let request = host.request(json!({
                "subtype":ATTACHED_REVIEW, "preview":held.preview, "display_id":display_id,
            }));
            let expires = async {
                if let Some(duration) = self.config.dialog_deadline() {
                    background_sessions::wait_for_peer_review_display(input, &display_id).await?;
                    tokio::time::sleep(duration).await;
                } else {
                    std::future::pending().await
                }
                Ok::<_, io::Error>(())
            };
            let detached = async {
                while background_sessions::attachment_started(input)? == Some(attachment) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Ok::<_, io::Error>(())
            };
            let decision = tokio::select! {
                biased;
                result = detached => {
                    result?;
                    continue;
                }
                _ = self.wait_for_review_change(&held) => continue,
                result = expires => {
                    result?;
                    None
                },
                reply = request => match reply?["behavior"].as_str() {
                    Some("allow") => Some(true),
                    Some("deny") => Some(false),
                    _ => continue,
                },
            };
            if background_sessions::attachment_started(input)? != Some(attachment) {
                continue;
            }
            if self.resolve_attached_review(&held.id, decision)? && decision.is_none() {
                host.event(json!({
                    "type":"system", "subtype":"peer_notification", "content":"Peer message expired.",
                }));
            }
        }
    }

    fn resolve_attached_review(&self, id: &str, allowed: Option<bool>) -> io::Result<bool> {
        let policy = self.refresh_policy();
        if policy.inbound.is_some() {
            return Ok(false);
        }
        let (resolved, source) = update_inbox(&self.path, |inbox| {
            let Some(messages) = inbox.get_mut("messages").and_then(Value::as_array_mut) else {
                return Ok((false, None));
            };
            let Some(index) = messages
                .iter()
                .position(|item| item["id"] == id && policy.decision(item) == Inbound::Hold)
            else {
                return Ok((false, None));
            };
            if allowed == Some(true) {
                messages[index]["approved"] = Value::Bool(true);
                messages[index]["held_since_ms"] = Value::Null;
                return Ok((true, None));
            }
            let item = messages.remove(index);
            Ok((true, item["address"].as_str().map(str::to_owned)))
        })?;
        if allowed.is_none()
            && let Some(source) = source
        {
            self.report_expired(&source);
        }
        Ok(resolved)
    }

    pub(crate) fn resolve_held(
        &self,
        id: &str,
        allowed: Option<bool>,
    ) -> io::Result<Option<Block>> {
        let policy = self.refresh_policy();
        if !self.review.terminal || policy.inbound.is_some() {
            return Ok(None);
        }
        let now = unix_millis();
        let deadline = self.review_duration(policy.inbound);
        let (block, source) = update_inbox(&self.path, |inbox| {
            let Some(messages) = inbox.get_mut("messages").and_then(Value::as_array_mut) else {
                return Ok((None, None));
            };
            let Some(index) = messages
                .iter()
                .position(|item| item["id"] == id && policy.decision(item) == Inbound::Hold)
            else {
                return Ok((None, None));
            };
            let item = messages.remove(index);
            if allowed.is_none() || expired(&item, now, deadline) {
                return Ok((None, item["address"].as_str().map(str::to_owned)));
            }
            let block = if allowed == Some(true) {
                deliver_message_block(&self.path, inbox, &item)?
            } else {
                None
            };
            Ok((block, None))
        })?;
        if let Some(source) = source {
            self.report_expired(&source);
        }
        Ok(block)
    }
}
