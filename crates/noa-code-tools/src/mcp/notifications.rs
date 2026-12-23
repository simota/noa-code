use std::future::Future;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering as AtomicOrdering};

use serde_json::{Value, json};
use tokio::sync::watch;

use super::progress::{PausedProgress, PendingProgress};
use super::{
    ChannelListener, ElicitationNotifications, RunningTool, WorkspaceRoots, background, channels,
    elicitation, modern_request,
};

pub struct ServerReply {
    pub(super) message: Value,
    pub(super) delivery: Option<elicitation::Delivery>,
}

impl ServerReply {
    pub async fn send_with<F: Future<Output = io::Result<()>>>(
        self,
        send: impl FnOnce(Value) -> F,
    ) -> io::Result<()> {
        send(self.message).await?;
        if let Some(delivery) = self.delivery {
            delivery.sent().await;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct ServerNotifications {
    pub(super) elicitation: Option<ElicitationNotifications>,
    pub(super) channel: Arc<std::sync::OnceLock<ChannelListener>>,
    pub(super) channel_sender: Arc<std::sync::OnceLock<channels::PermissionSink>>,
    pub(super) roots: Option<WorkspaceRoots>,
    pub(super) list_changes: watch::Sender<InventoryVersions>,
    pub(super) list_changed: Arc<AtomicU8>,
    pub(super) disconnected: Arc<AtomicBool>,
    pub(super) progress: PendingProgress,
}

#[derive(Clone, Copy)]
pub(super) enum ListKind {
    Tools = 0,
    Prompts = 1,
    Resources = 2,
}

impl ListKind {
    pub(super) const ALL: [Self; 3] = [Self::Tools, Self::Prompts, Self::Resources];

    pub(super) fn bit(self) -> u8 {
        1 << self as u8
    }

    fn capability(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Prompts => "prompts",
            Self::Resources => "resources",
        }
    }

    fn notification(method: &str) -> Option<Self> {
        match method {
            "notifications/tools/list_changed" => Some(Self::Tools),
            "notifications/prompts/list_changed" => Some(Self::Prompts),
            "notifications/resources/list_changed" => Some(Self::Resources),
            _ => None,
        }
    }

    fn filter_key(self) -> &'static str {
        match self {
            Self::Tools => "toolsListChanged",
            Self::Prompts => "promptsListChanged",
            Self::Resources => "resourcesListChanged",
        }
    }

    pub(super) fn supported(capabilities: &Value) -> u8 {
        Self::ALL
            .into_iter()
            .filter(|kind| capabilities[kind.capability()]["listChanged"] == true)
            .fold(0, |bits, kind| bits | kind.bit())
    }
}

pub struct ListSubscription {
    request: Value,
    notifications: ServerNotifications,
    requested: u8,
    acknowledged: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubscriptionMessage {
    Unrelated,
    Notification,
    Acknowledged,
    Closed,
}

impl ListSubscription {
    pub(super) fn new(
        id: u64,
        requested: u8,
        notifications: ServerNotifications,
        capabilities: Value,
    ) -> Self {
        let mut filter = serde_json::Map::new();
        for kind in ListKind::ALL {
            if requested & kind.bit() != 0 {
                filter.insert(kind.filter_key().into(), Value::Bool(true));
            }
        }
        Self {
            request: modern_request(
                id,
                "subscriptions/listen",
                json!({"notifications":filter}),
                capabilities,
            ),
            notifications,
            requested,
            acknowledged: None,
        }
    }

    pub fn request(&self) -> &Value {
        &self.request
    }

    pub fn reopen(&mut self, id: String) {
        self.request["id"] = Value::String(id);
        self.acknowledged = None;
    }

    pub fn disconnected(&self) {
        self.notifications.disconnected();
    }

    pub fn route(&mut self, message: &Value) -> SubscriptionMessage {
        use SubscriptionMessage::*;

        if message["jsonrpc"] != "2.0" {
            return Unrelated;
        }
        let id = &self.request["id"];
        if message.get("id") == Some(id) && message.get("method").is_none() {
            self.acknowledged = Some(0);
            return Closed;
        }
        let params = &message["params"];
        if message.get("id").is_some()
            || params["_meta"]["io.modelcontextprotocol/subscriptionId"] != *id
        {
            return Unrelated;
        }
        if message["method"] == "notifications/subscriptions/acknowledged"
            && self.acknowledged.is_none()
        {
            let filter = &params["notifications"];
            let honored = ListKind::ALL
                .into_iter()
                .filter(|kind| filter[kind.filter_key()] == true)
                .fold(0, |bits, kind| bits | kind.bit())
                & self.requested;
            self.acknowledged = Some(honored);
            if honored == 0 {
                return Closed;
            }
            self.notifications.advance_lists(honored);
            return Acknowledged;
        }
        if let Some(kind) = message["method"].as_str().and_then(ListKind::notification)
            && self.acknowledged.unwrap_or(0) & kind.bit() != 0
        {
            self.notifications.advance_lists(kind.bit());
        }
        Notification
    }
}

#[derive(Clone, Copy, Default)]
pub struct InventoryVersions(pub(super) [u64; 3]);

impl InventoryVersions {
    pub fn tools_changed_since(self, previous: Self) -> bool {
        self.changed_since(previous, ListKind::Tools)
    }

    pub(super) fn changed_since(self, previous: Self, kind: ListKind) -> bool {
        self.0[kind as usize] != previous.0[kind as usize]
    }

    pub(super) fn advance(&mut self, kind: ListKind) {
        self.0[kind as usize] = self.0[kind as usize].wrapping_add(1);
    }
}

impl ServerNotifications {
    pub fn disconnected(&self) {
        if !self.disconnected.swap(true, AtomicOrdering::Relaxed) {
            self.list_changes.send_modify(|_| {});
        }
    }

    pub fn wants_stream(&self) -> bool {
        self.elicitation.is_some() || self.list_changed.load(AtomicOrdering::Relaxed) != 0
    }

    pub fn roots_reply(&self, message: &Value) -> Option<Value> {
        let roots = self.roots.as_ref()?;
        let id = message.get("id")?;
        (message["jsonrpc"] == "2.0" && message["method"] == "roots/list")
            .then(|| json!({"jsonrpc":"2.0","id":id,"result":roots.list()}))
    }

    pub(super) fn supports_updates(&self, kind: ListKind) -> bool {
        self.list_changed.load(AtomicOrdering::Relaxed) & kind.bit() != 0
    }

    fn advance_lists(&self, changed: u8) {
        self.list_changes.send_modify(|versions| {
            for kind in ListKind::ALL {
                if changed & kind.bit() != 0 {
                    versions.advance(kind);
                }
            }
        });
    }

    pub async fn receive(&self, message: &Value) {
        if message["jsonrpc"] == "2.0" && message.get("id").is_none() {
            if message["method"] == channels::NOTIFICATION {
                if let Some(channel) = self.channel.get() {
                    channel.receive(&message["params"]);
                }
            } else if message["method"] == channels::VERDICT {
                if let Some(channel) = self.channel.get() {
                    channel.receive_verdict(&message["params"]);
                }
            } else if message["method"] == "notifications/progress" {
                self.receive_progress(&message["params"]);
            } else if let Some(kind) = message["method"].as_str().and_then(ListKind::notification)
                && self.supports_updates(kind)
            {
                self.advance_lists(kind.bit());
            } else if let Some(elicitation) = &self.elicitation {
                elicitation.receive(message).await;
            }
        }
    }

    fn receive_progress(&self, params: &Value) {
        let (Some(token), Some(amount)) = (
            params["progressToken"].as_u64(),
            params["progress"].as_f64(),
        ) else {
            return;
        };
        let pending = self.progress.lock().expect("MCP tool progress");
        if let Some(update) = pending.get(&token) {
            let advanced = update.clock.send_if_modified(|last| {
                if last.amount.is_some_and(|previous| amount <= previous) {
                    return false;
                }
                last.amount = Some(amount);
                last.at = tokio::time::Instant::now();
                true
            });
            if advanced && let Some(call) = &update.background {
                call.report_progress(params, amount);
            }
        }
    }

    pub(super) fn pause_progress(&self, token: u64) -> Option<PausedProgress> {
        let update = self
            .progress
            .lock()
            .expect("MCP tool progress")
            .get(&token)?
            .clock
            .clone();
        update.send_modify(|latest| latest.paused = true);
        Some(PausedProgress(update))
    }

    fn pause_background_promotion(&self) -> Vec<background::Eliciting> {
        self.progress
            .lock()
            .expect("MCP tool progress")
            .values()
            .filter_map(|progress| progress.background.as_ref())
            .map(RunningTool::waiting_for_input)
            .collect()
    }
}

pub async fn respond_to_server(
    message: &Value,
    notifications: Option<&ServerNotifications>,
) -> Option<ServerReply> {
    let method = message["method"].as_str()?;
    if let Some(id) = message.get("id") {
        let reply = if let Some(reply) =
            notifications.and_then(|session| session.roots_reply(message))
        {
            reply
        } else {
            match (
                method,
                notifications.and_then(|session| session.elicitation.as_ref()),
            ) {
                ("ping", _) => json!({"jsonrpc":"2.0","id":id,"result":{}}),
                ("elicitation/create", Some(session)) => {
                    let _waiting =
                        notifications.map(ServerNotifications::pause_background_promotion);
                    return Some(session.respond(id, &message["params"]).await);
                }
                _ => {
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})
                }
            }
        };
        return Some(ServerReply {
            message: reply,
            delivery: None,
        });
    }
    if let Some(session) = notifications {
        session.receive(message).await;
    }
    None
}
