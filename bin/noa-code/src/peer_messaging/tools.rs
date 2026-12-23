use std::sync::Arc;

use noa_code_agent::{AgentMessage, AgentMessageBody};
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::Approval;
use serde_json::{Value, json};

use super::peers::Peer;
use super::{Inbound, Session};
use crate::agent_profiles::authorize_message;
use crate::tui::safe_text;

pub(crate) struct List {
    pub(crate) session: Arc<Session>,
    pub(crate) approve: Approval,
}

fn matching_peer<'a>(peers: &'a [Peer], target: &str) -> Result<Option<&'a Peer>, ToolOutput> {
    let mut matching = peers.iter().filter(|peer| peer.addressed_by(target));
    let peer = matching.next();
    if matching.next().is_some() {
        return Err(ToolOutput::error(
            "More than one session has that name. Use ListAgents to find the session ID.",
        ));
    }
    Ok(peer)
}

#[async_trait]
impl Tool for List {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ListAgents".into(),
            description: "List other local sessions available to SendMessage by name or ID.".into(),
            input_schema: json!({"type":"object","properties":{"q":{"type":"string"}},"additionalProperties":false}),
        }
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        if let Err(error) = self.session.rules.authorize_named_tool(
            "ListAgents",
            "list local sessions",
            self.approve,
        ) {
            return error;
        }
        match self
            .session
            .listing(input["q"].as_str().unwrap_or_default())
        {
            Ok(listing) => ToolOutput::ok(listing),
            Err(error) => ToolOutput::error(format!("Cannot list local sessions: {error}")),
        }
    }
}

pub(crate) struct Send {
    pub(crate) session: Arc<Session>,
    pub(crate) existing: Option<Box<dyn Tool>>,
    pub(crate) approve: Approval,
}

#[async_trait]
impl Tool for Send {
    fn spec(&self) -> ToolSpec {
        let mut spec = self.existing.as_ref().map_or_else(|| ToolSpec {
            name: "SendMessage".into(), description: String::new(),
            input_schema: json!({"type":"object","properties":{"to":{"type":"string"},"message":{"type":"string"},"summary":{"type":"string"}},"required":["to","message"],"additionalProperties":false}),
        }, |tool| tool.spec());
        spec.description.push_str(" Use ListAgents to find local sessions. Send plain text or set notify_when_idle for a one-time notice from a local session.");
        spec.input_schema["properties"]["notify_when_idle"] = json!({"type":"boolean"});
        spec.input_schema["required"] = json!(["to"]);
        spec
    }

    async fn run(&self, mut input: Value, cx: &ToolContext) -> ToolOutput {
        let watch = match &input["notify_when_idle"] {
            Value::Bool(watch) => *watch,
            Value::Null => false,
            _ => return ToolOutput::rejected("notify_when_idle must be a boolean."),
        };
        if !watch && let Some(object) = input.as_object_mut() {
            object.remove("notify_when_idle");
        }
        let target = input["to"].as_str().unwrap_or_default().trim();
        let peers = match self.session.peers() {
            Ok(peers) => peers,
            Err(error) if self.existing.is_none() => {
                return ToolOutput::error(format!("Cannot list local sessions: {error}"));
            }
            Err(_) => Vec::new(),
        };
        let initial_peer = match matching_peer(&peers, target) {
            Ok(Some(peer)) => peer,
            Ok(None) => {
                if watch {
                    return ToolOutput::rejected(
                        "Idle notifications require a reachable local session.",
                    );
                }
                if let Some(existing) = &self.existing {
                    return existing.run(input, cx).await;
                }
                return ToolOutput::error(
                    "No reachable local session by that name. Use ListAgents to find its ID.",
                );
            }
            Err(error) => return error,
        };
        if self.session.rules.isolate_peer_machines()
            && initial_peer.is_remote_machine()
            && let Err(error) = self
                .session
                .rules
                .authorize_cross_machine_send_message(self.approve, &input)
                .await
        {
            return error;
        }
        if watch {
            return self.subscribe(&peers, input).await;
        }
        let message = match AgentMessage::parse(&input) {
            Ok(message) => message,
            Err(error) => return error,
        };
        let message = match authorize_message(&self.session.rules, self.approve, message).await {
            Ok(message) => message,
            Err(error) => return error,
        };
        let AgentMessageBody::Text(text) = message.body else {
            return ToolOutput::rejected("Local sessions accept plain text messages.");
        };
        let peer = match matching_peer(&peers, &message.to) {
            Ok(Some(peer)) => peer,
            Ok(None) => {
                return ToolOutput::error(
                    "The approved recipient is not a reachable local session.",
                );
            }
            Err(error) => return error,
        };
        self.deliver(peer, &text)
    }
}

impl Send {
    async fn subscribe(&self, peers: &[Peer], input: Value) -> ToolOutput {
        let rules = &self.session.rules;
        let input = match rules.authorize_send_message(self.approve, &input).await {
            Ok(Some(replacement)) => match rules.review_send_message_rewrite(&replacement).await {
                Ok(input) => input.unwrap_or(replacement.input),
                Err(error) => return error,
            },
            Ok(None) => input,
            Err(error) => return error,
        };
        let Some(target) = input["to"].as_str().map(str::trim) else {
            return ToolOutput::rejected("Idle notifications require a local session name or ID.");
        };
        let peer = match matching_peer(peers, target) {
            Ok(Some(peer)) => peer,
            Ok(None) => {
                return ToolOutput::rejected(
                    "Idle notifications require a reachable local session.",
                );
            }
            Err(error) => return error,
        };
        let text = match &input["message"] {
            Value::Null => None,
            Value::String(text) => Some(text.as_str()).filter(|text| !text.trim().is_empty()),
            _ => return ToolOutput::rejected("Local sessions accept plain text messages."),
        };
        if input["notify_when_idle"] == true {
            match self.session.watch_idle(peer, text) {
                Ok(()) => ToolOutput::ok(format!(
                    "Requested an idle notification from {}.",
                    safe_text(&peer.name)
                )),
                Err(error) => ToolOutput::error(format!(
                    "Failed to send to {}: {error}",
                    safe_text(&peer.name)
                )),
            }
        } else {
            match text {
                Some(text) => self.deliver(peer, text),
                None => {
                    ToolOutput::rejected("SendMessage requires a message or an idle notification.")
                }
            }
        }
    }

    pub(super) fn deliver(&self, peer: &Peer, text: &str) -> ToolOutput {
        let name = safe_text(&peer.name);
        match self.session.deliver(peer, text) {
            Ok(Inbound::Accept) => ToolOutput::ok(format!("Message sent to {name}.")),
            Ok(Inbound::Hold) => {
                ToolOutput::ok(format!("Message held by {name}'s inbound policy."))
            }
            Ok(Inbound::Refuse) => {
                ToolOutput::rejected(format!("{name} refuses incoming messages."))
            }
            Err(error) => ToolOutput::error(format!("Failed to send to {name}: {error}")),
        }
    }
}
