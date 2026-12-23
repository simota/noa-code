use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use regex::Regex;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::mcp::IoFuture;

pub(in crate::mcp) const VERDICT: &str = "notifications/claude/channel/permission";
const REQUEST: &str = "notifications/claude/channel/permission_request";

#[derive(Clone)]
pub(in crate::mcp) struct PermissionSink {
    pub(crate) send: Arc<dyn Fn(Value) -> IoFuture<'static, ()> + Send + Sync>,
    pub(crate) lifetime: Weak<()>,
    pub(crate) disconnected: Arc<AtomicBool>,
}

impl PermissionSink {
    fn active(&self) -> bool {
        self.lifetime.strong_count() != 0 && !self.disconnected.load(Ordering::Acquire)
    }
}

#[derive(Clone, Default)]
pub struct ChannelRelay(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    sinks: Vec<Weak<PermissionSink>>,
    issued: BTreeSet<String>,
    pending: BTreeMap<String, Pending>,
}

struct Pending {
    sinks: Vec<Weak<PermissionSink>>,
    verdict: oneshot::Sender<bool>,
}

impl ChannelRelay {
    pub(super) fn register(&self, sink: PermissionSink) -> Arc<PermissionSink> {
        let sink = Arc::new(sink);
        let mut state = self.0.lock().expect("channel permissions");
        state.sinks.retain(|sink| sink.strong_count() > 0);
        state.sinks.push(Arc::downgrade(&sink));
        sink
    }

    pub fn available(&self) -> bool {
        self.0
            .lock()
            .expect("channel permissions")
            .sinks
            .iter()
            .filter_map(Weak::upgrade)
            .any(|sink| sink.active())
    }

    pub fn open(&self, request_id: String, fields: PermissionFields) -> Option<ChannelPermission> {
        let mut state = self.0.lock().expect("channel permissions");
        let sinks: Vec<_> = state
            .sinks
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|sink| sink.active())
            .collect();
        if sinks.is_empty() || !state.issued.insert(request_id.clone()) {
            return None;
        }
        let (verdict, response) = oneshot::channel();
        state.pending.insert(
            request_id.clone(),
            Pending {
                sinks: sinks.iter().map(Arc::downgrade).collect(),
                verdict,
            },
        );
        let notification = json!({"jsonrpc":"2.0","method":REQUEST,"params":{
            "request_id":request_id,"tool_name":fields.tool_name,"description":fields.description,"input_preview":fields.input_preview,
        }});
        Some(ChannelPermission {
            relay: self.clone(),
            id: request_id,
            sinks,
            response,
            notification,
        })
    }

    pub(super) fn receive(&self, sink: &Arc<PermissionSink>, params: &Value) {
        let (Some(id), Some("allow" | "deny")) =
            (params["request_id"].as_str(), params["behavior"].as_str())
        else {
            return;
        };
        let mut state = self.0.lock().expect("channel permissions");
        if sink.active()
            && state.pending.get(id).is_some_and(|pending| {
                let caller = Arc::downgrade(sink);
                pending.sinks.iter().any(|sink| Weak::ptr_eq(sink, &caller))
            })
            && let Some(pending) = state.pending.remove(id)
        {
            let _ = pending.verdict.send(params["behavior"] == "allow");
        }
    }
}

pub struct PermissionFields {
    tool_name: String,
    description: String,
    input_preview: String,
}

impl PermissionFields {
    pub fn new(tool: &str, input: &Value) -> Self {
        let description = if tool == "Bash" {
            input["description"]
                .as_str()
                .filter(|description| {
                    !description.trim().is_empty()
                        && input["command"].as_str() != Some(*description)
                })
                .unwrap_or("Run shell command")
                .to_owned()
        } else {
            match tool {
                "Write" => "Write a file".into(),
                "Edit" => "Edit a file".into(),
                _ => format!("Use {tool}"),
            }
        };
        let input_preview = if let Some(fields) = input.as_object() {
            let fields = fields
                .iter()
                .map(|(field, value)| {
                    let key = Value::String(permission_text(field));
                    let value = match value {
                        Value::String(text) => Value::String(permission_text(text)),
                        Value::Object(_) | Value::Array(_) => {
                            let text = value.to_string();
                            let normalized = permission_text(&text);
                            if text == normalized {
                                value.clone()
                            } else {
                                Value::String(normalized)
                            }
                        }
                        _ => value.clone(),
                    };
                    format!("{key}:{value}")
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{fields}}}")
        } else {
            "{}".into()
        };
        Self {
            tool_name: permission_text(tool),
            description: permission_text(&description),
            input_preview,
        }
    }
}

static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?-u:\b(?:sk-ant-[A-Za-z0-9_-]{16,}|sk-proj-[A-Za-z0-9_-]{16,}|sk-[A-Za-z0-9]{20,}",
        r"|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|xox[baprs]-[A-Za-z0-9-]{12,}",
        r"|AIza[A-Za-z0-9_-]{30,}|(?:AKIA|ASIA)[A-Z0-9]{16})\b)"
    ))
    .expect("credential token patterns")
});

fn permission_text(text: &str) -> String {
    let masked = CREDENTIAL.replace_all(text, "[REDACTED]");
    let mut visible = String::new();
    let mut hidden = crate::prompt_unicode::invisible_ranges(&masked).peekable();
    for (index, character) in masked.char_indices() {
        if hidden.peek().is_some_and(|range| range.start == index) {
            hidden.next();
            visible.push_str(&format!("\\u{{{:x}}}", character as u32));
        } else if matches!(character, '\u{2018}'..='\u{201f}' | '\u{2032}'..='\u{2037}' | '‹' | '›' | '〈' | '〉' | '＜' | '＞' | '＂' | '＇')
        {
            visible.push_str(&format!("\\u{{{:x}}}", character as u32));
        } else {
            visible.push(character);
        }
    }
    let folded = visible.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = folded.chars().count();
    if count <= 3500 {
        return folded;
    }
    let head_end = folded.char_indices().nth(1700).expect("long preview").0;
    let tail_start = folded
        .char_indices()
        .rev()
        .nth(1699)
        .expect("long preview")
        .0;
    format!(
        "{} ⋯ {} code points elided ⋯ {}",
        &folded[..head_end],
        count - 3400,
        &folded[tail_start..]
    )
}

pub struct ChannelPermission {
    relay: ChannelRelay,
    id: String,
    sinks: Vec<Arc<PermissionSink>>,
    response: oneshot::Receiver<bool>,
    notification: Value,
}

impl ChannelPermission {
    pub async fn verdict(mut self) -> Option<bool> {
        let mut deliveries = JoinSet::new();
        for sink in self.sinks.drain(..) {
            let notification = self.notification.clone();
            deliveries.spawn(async move {
                if sink.active() {
                    (sink.send)(notification).await.is_ok()
                } else {
                    false
                }
            });
        }
        let mut delivered = false;
        while !deliveries.is_empty() {
            tokio::select! {
                result = &mut self.response => return result.ok(),
                result = deliveries.join_next() => delivered |= matches!(result, Some(Ok(true))),
            }
        }
        if delivered {
            (&mut self.response).await.ok()
        } else {
            self.response.try_recv().ok()
        }
    }
}

impl Drop for ChannelPermission {
    fn drop(&mut self) {
        self.relay
            .0
            .lock()
            .expect("channel permissions")
            .pending
            .remove(&self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn sink(messages: mpsc::UnboundedSender<Value>, life: &Arc<()>) -> PermissionSink {
        PermissionSink {
            send: Arc::new(move |message| {
                let messages = messages.clone();
                Box::pin(async move { messages.send(message).map_err(std::io::Error::other) })
            }),
            lifetime: Arc::downgrade(life),
            disconnected: Arc::default(),
        }
    }

    #[tokio::test]
    async fn relay_accepts_one_verdict_from_the_original_active_connections() {
        let relay = ChannelRelay::default();
        let life = Arc::new(());
        let (send, mut messages) = mpsc::unbounded_channel();
        let first = relay.register(sink(send.clone(), &life));
        let second = relay.register(sink(send.clone(), &life));
        let prompt = || PermissionFields::new("Write", &json!({"file_path":"fixture.txt"}));
        let original = relay.open("abcde".into(), prompt()).unwrap();
        let late = relay.register(sink(send, &life));
        let task = tokio::spawn(original.verdict());
        for _ in 0..2 {
            let message = messages.recv().await.unwrap();
            assert_eq!(message["method"], REQUEST);
            assert_eq!(message["params"]["request_id"], "abcde");
        }
        relay.receive(&late, &json!({"request_id":"abcde","behavior":"allow"}));
        relay.receive(&first, &json!({"request_id":"unknown","behavior":"allow"}));
        first.disconnected.store(true, Ordering::Release);
        relay.receive(&first, &json!({"request_id":"abcde","behavior":"allow"}));
        relay.receive(&second, &json!({"request_id":"abcde","behavior":"deny"}));
        relay.receive(&second, &json!({"request_id":"abcde","behavior":"allow"}));
        assert_eq!(task.await.unwrap(), Some(false));
        assert!(relay.open("abcde".into(), prompt()).is_none());
        let cancelled = relay.open("bcdef".into(), prompt()).unwrap();
        drop(cancelled);
        relay.receive(&second, &json!({"request_id":"bcdef","behavior":"allow"}));
        assert!(relay.0.lock().unwrap().pending.is_empty());
        assert!(relay.open("bcdef".into(), prompt()).is_none());
    }

    #[test]
    fn permission_preview_masks_tokens_and_keeps_both_ends_of_each_field() {
        let token = "ghp_000000000000000000000000000000000000";
        let command = format!("printf  {token}\t\n{} and-finish", "界".repeat(4000));
        let fields = PermissionFields::new(
            "Bash",
            &json!({
                "command":command,
                "description": format!("Show {token} \u{202e} text"),
                "cwd":"fixture",
            }),
        );
        assert_eq!(fields.description, "Show [REDACTED] \\u{202e} text");
        let preview: Value = serde_json::from_str(&fields.input_preview).unwrap();
        let value = preview["command"].as_str().unwrap();
        assert!(value.starts_with("printf [REDACTED]") && value.ends_with("and-finish"));
        assert!(value.contains("code points elided") && value.chars().count() <= 3500);
        assert_eq!(preview["cwd"], "fixture");
        assert_eq!(
            PermissionFields::new("Bash", &json!({"command":command})).description,
            "Run shell command"
        );
    }
}
