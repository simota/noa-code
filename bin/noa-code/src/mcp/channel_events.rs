use noa_code_tools::mcp;

use super::{Connections, channels};

impl Connections {
    pub(crate) fn channel_relay(&self) -> Option<&mcp::ChannelRelay> {
        Some(&self.policy.as_ref()?.channels.as_ref()?.relay)
    }

    pub(crate) fn channels_enabled(&self) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|policy| policy.channels.is_some())
    }

    pub(crate) fn watches_channel_events(&self) -> bool {
        self.peers.is_some() || self.channels_enabled()
    }

    pub(crate) fn channel_events_pending(&self) -> bool {
        self.peers
            .as_deref()
            .is_some_and(crate::peer_messaging::Session::pending)
            || self
                .policy
                .as_ref()
                .and_then(|policy| policy.channels.as_ref())
                .is_some_and(channels::Session::pending)
    }

    pub(crate) fn take_channel_events(&self, peer_limit: usize) -> Vec<noa_code_core::Block> {
        let mut events = self
            .policy
            .as_ref()
            .and_then(|policy| policy.channels.as_ref())
            .map_or_else(Vec::new, |session| {
                session.take(|source| {
                    self.get(source)
                        .is_some_and(|entry| entry.state != "disabled")
                })
            });
        if let Some(peers) = &self.peers {
            events.extend(peers.take(peer_limit));
        }
        events
    }
}
