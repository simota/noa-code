use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::mpsc;

mod relay;
pub use relay::{ChannelPermission, ChannelRelay, PermissionFields};
pub(super) use relay::{PermissionSink, VERDICT};

pub const NOTIFICATION: &str = "notifications/claude/channel";

#[derive(Debug)]
pub struct ChannelEvent {
    pub source: Arc<str>,
    pub content: String,
    pub meta: BTreeMap<String, String>,
}

#[derive(Clone)]
pub struct ChannelListener {
    source: Arc<str>,
    events: mpsc::Sender<ChannelEvent>,
    relay: Option<ChannelRelay>,
    peer: Option<Arc<PermissionSink>>,
}

impl ChannelListener {
    pub fn new(source: &str, events: mpsc::Sender<ChannelEvent>) -> Self {
        Self {
            source: source.into(),
            events,
            relay: None,
            peer: None,
        }
    }

    pub fn with_relay(mut self, relay: ChannelRelay) -> Self {
        self.relay = Some(relay);
        self
    }

    pub(super) fn bind_permission_sink(mut self, sink: PermissionSink) -> Self {
        if let Some(relay) = &self.relay {
            self.peer = Some(relay.register(sink));
        }
        self
    }

    pub(super) fn receive_verdict(&self, params: &Value) {
        if let (Some(relay), Some(peer)) = (&self.relay, &self.peer) {
            relay.receive(peer, params);
        }
    }

    pub(super) fn receive(&self, params: &Value) {
        let Some(content) = params["content"]
            .as_str()
            .filter(|text| !text.trim().is_empty() && text.len() <= 65_536)
        else {
            return;
        };
        let meta = params["meta"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(name, value)| {
                let value = value.as_str()?;
                (!name.is_empty()
                    && name != "source"
                    && name.len() <= 64
                    && value.len() <= 4096
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
                .then(|| (name.clone(), value.to_owned()))
            })
            .take(32)
            .collect();
        let _ = self.events.try_send(ChannelEvent {
            source: self.source.clone(),
            content: content.to_owned(),
            meta,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn channel_events_keep_the_configured_source_and_filter_metadata() {
        let (sender, mut receiver) = mpsc::channel(1);
        let listener = ChannelListener::new("fixture", sender);
        listener.receive(&json!({"content":12}));
        listener.receive(&json!({"content":"alert","meta":{"source":"forged","run_id":"37","bad-key":"omitted","number":12}}));
        listener.receive(&json!({"content":"queue is full"}));
        let event = receiver.try_recv().unwrap();
        assert_eq!(&*event.source, "fixture");
        assert_eq!(event.content, "alert");
        assert_eq!(event.meta, BTreeMap::from([("run_id".into(), "37".into())]));
        assert!(receiver.try_recv().is_err());
    }
}
