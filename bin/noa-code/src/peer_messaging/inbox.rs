use std::collections::BTreeMap;
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;
use std::time::Duration;

use noa_code_core::Block;
use noa_code_core::file_lock::held_exclusively;
use serde_json::{Map, Value, json};

use super::message_text::peer_context;
use super::{
    DELIVERY_FAILURES, DeliveryPolicy, EMPTY_MESSAGE_FRAME, INBOX, INBOX_LOCK, Inbound, LEASE,
    MAX_ACCEPTED, MAX_HELD, MAX_MESSAGE_CHARS, MAX_RECENT_MESSAGES_PER_SENDER, PAYLOAD_FILES,
    RECENT_MESSAGE_WINDOW_MS, RECORD, payload, unix_millis,
};
use crate::{managed_sessions, settings};

pub(super) fn live(path: &Path) -> io::Result<bool> {
    let lease = match File::open(path.join(LEASE)) {
        Ok(lease) => lease,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    held_exclusively(&lease)
}

pub(super) fn queued(inbox: &Map<String, Value>) -> &[Value] {
    inbox
        .get("messages")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(super) fn excess_holds(queue: &[Value], policy: DeliveryPolicy) -> usize {
    if queue.len() <= MAX_HELD {
        return 0;
    }
    queue
        .iter()
        .filter(|item| policy.decision(item) == Inbound::Hold)
        .count()
        .saturating_sub(MAX_HELD)
}

pub(super) type DroppedHolds = BTreeMap<String, u64>;

pub(super) fn drop_oldest_holds(queue: &mut Vec<Value>, policy: DeliveryPolicy) -> DroppedHolds {
    let mut dropped = DroppedHolds::new();
    let mut excess = excess_holds(queue, policy);
    if excess == 0 {
        return dropped;
    }
    queue.retain(|item| {
        if excess > 0 && policy.decision(item) == Inbound::Hold {
            excess -= 1;
            if let Some(source) = item["address"].as_str().filter(|source| !source.is_empty()) {
                *dropped.entry(source.to_owned()).or_default() += 1;
            }
            false
        } else {
            true
        }
    });
    dropped
}

pub(super) fn idle_requests(inbox: &Map<String, Value>) -> Option<&Map<String, Value>> {
    inbox.get("idle_requests").and_then(Value::as_object)
}

pub(super) fn idle_request_expired(request: &Value, now: u64) -> bool {
    request["deadline"]
        .as_u64()
        .is_none_or(|deadline| deadline <= now)
}

pub(super) fn idle_requests_need_attention(
    inbox: &Map<String, Value>,
    policy: DeliveryPolicy,
    now: u64,
) -> bool {
    idle_requests(inbox).is_some_and(|requests| {
        if policy.inbound == Some(Inbound::Refuse) {
            !requests.is_empty()
        } else {
            requests.values().any(|request| {
                request["ready"].is_null()
                    && (request["awaiting_message"] != true || idle_request_expired(request, now))
            })
        }
    })
}

pub(super) fn has_delivery_notices(inbox: &Map<String, Value>) -> bool {
    inbox
        .get("delivery_notices")
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty())
}

pub(super) fn has_delivery_failures(inbox: &Map<String, Value>) -> bool {
    inbox
        .get(DELIVERY_FAILURES)
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty())
}

pub(super) fn remaining(item: &Value, now: u64, deadline: Option<Duration>) -> Option<Duration> {
    Some(deadline?.saturating_sub(Duration::from_millis(
        now.saturating_sub(item["held_since_ms"].as_u64()?),
    )))
}

pub(super) fn expired(item: &Value, now: u64, deadline: Option<Duration>) -> bool {
    remaining(item, now, deadline).is_some_and(|time| time.is_zero())
}

pub(super) fn update_inbox<T>(
    path: &Path,
    operation: impl FnOnce(&mut Map<String, Value>) -> io::Result<T>,
) -> io::Result<T> {
    let inbox_path = path.join(INBOX);
    let _lock = settings::lock_personal_file(&path.join(INBOX_LOCK))?;
    if !live(path)? {
        return Err(io::Error::other("The receiving session has exited"));
    }
    let mut inbox = settings::read_object(&inbox_path, path)?;
    let result = operation(&mut inbox)?;
    if settings::read_object(&path.join(RECORD), path)?.get(PAYLOAD_FILES)
        == Some(&Value::Bool(true))
    {
        payload::commit(path, &mut inbox)?;
    } else {
        settings::replace_object(&inbox_path, &inbox)?;
    }
    Ok(result)
}

pub(super) fn record_recent_message(
    inbox: &mut Map<String, Value>,
    address: &str,
    text: &str,
    now: u64,
) -> io::Result<()> {
    let mut fingerprint = DefaultHasher::new();
    text.hash(&mut fingerprint);
    let fingerprint = fingerprint.finish();
    let recent = inbox
        .entry("recent")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| io::Error::other("Invalid peer inbox"))?;
    recent.retain(|item| {
        let time = item["time_ms"].as_u64().or_else(|| {
            item["time"]
                .as_u64()
                .map(|seconds| seconds.saturating_mul(1_000))
        });
        time.is_some_and(|at| now.saturating_sub(at) < RECENT_MESSAGE_WINDOW_MS)
    });
    let mut count = 0;
    for item in recent.iter().filter(|item| item["address"] == address) {
        if item["fingerprint"] == fingerprint {
            return Err(io::Error::other(
                "An identical peer message was sent to this session recently. The repeated message was not delivered.",
            ));
        }
        count += 1;
    }
    if count >= MAX_RECENT_MESSAGES_PER_SENDER {
        return Err(io::Error::other(format!(
            "Too many messages to this session just now. You sent {count} recently. Combine the remaining messages or wait before sending again."
        )));
    }
    recent.push(
        json!({"address": address, "fingerprint": fingerprint, "time": now / 1_000, "time_ms":now}),
    );
    Ok(())
}

pub(super) fn queue_message(
    inbox: &mut Map<String, Value>,
    sender: &str,
    address: &str,
    (bypass, own_child): (bool, bool),
    text: &str,
    policy: DeliveryPolicy,
    idle_request: Option<&str>,
) -> io::Result<DroppedHolds> {
    let now = unix_millis();
    record_recent_message(inbox, address, text, now)?;
    let queue = inbox
        .entry("messages")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| io::Error::other("Invalid peer inbox"))?;
    let decision = policy.for_sender(bypass, own_child);
    if decision == Inbound::Accept
        && queue
            .iter()
            .filter(|item| policy.decision(item) == Inbound::Accept)
            .count()
            >= MAX_ACCEPTED
    {
        return Err(io::Error::other(format!(
            "The peer inbox already has {MAX_ACCEPTED} messages waiting for delivery"
        )));
    }
    let default_hold = policy.inbound.is_none() && decision == Inbound::Hold;
    let id =
        idle_request.map_or_else(managed_sessions::random_session_id, |id| Ok(id.to_owned()))?;
    queue.push(json!({
        "id": id,
        "sender": sender, "address": address, "bypass": bypass, "text": text,
        "own_child": own_child,
        "held_since_ms": default_hold.then_some(now),
    }));
    Ok(drop_oldest_holds(queue, policy))
}

pub(super) fn deliver_message_block(
    path: &Path,
    inbox: &mut Map<String, Value>,
    item: &Value,
) -> io::Result<Option<Block>> {
    let Some(sender) = item["sender"].as_str() else {
        return Ok(None);
    };
    let Some(body) = payload::text(path, item)? else {
        return Ok(None);
    };
    if let Some(id) = item["id"].as_str()
        && let Some(request) = inbox
            .get_mut("idle_requests")
            .and_then(Value::as_object_mut)
            .and_then(|requests| requests.get_mut(id))
            .and_then(Value::as_object_mut)
    {
        request.remove("awaiting_message");
    }
    Ok(Some(peer_context(
        sender,
        item["address"].as_str().unwrap_or_default(),
        &body,
    )))
}

pub(super) fn validate_message(text: &str) -> io::Result<()> {
    if text.trim().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Peer messages require nonempty plain text",
        ));
    }
    let content = serde_json::to_string(text)?;
    let length = EMPTY_MESSAGE_FRAME.len() - 2 + content.encode_utf16().count();
    if length > MAX_MESSAGE_CHARS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "Message too large for cross-session delivery: the serialized message is {} characters and the limit is {}. Shorten the message or split it into smaller messages.",
                grouped_count(length),
                grouped_count(MAX_MESSAGE_CHARS),
            ),
        ));
    }
    Ok(())
}

fn grouped_count(count: usize) -> String {
    let digits = count.to_string();
    let mut formatted = String::new();
    for (position, digit) in digits.chars().enumerate() {
        if position > 0 && (digits.len() - position).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(digit);
    }
    formatted
}
