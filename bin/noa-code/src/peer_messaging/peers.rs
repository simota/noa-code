use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::inbox::live;
use super::{DeliveryPolicy, RECORD, Session};
use crate::tui::safe_text;
use crate::{managed_sessions, settings};

pub(crate) struct Mentions {
    pub(crate) context: String,
    pub(crate) attachment_text: String,
}

pub(super) struct Peer {
    pub(super) id: String,
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) cwd: String,
    pub(super) socket: Option<PathBuf>,
    pub(super) machine: Option<String>,
    pub(super) policy: DeliveryPolicy,
}

impl Session {
    pub(super) fn peers(&self) -> io::Result<Vec<Peer>> {
        let mut peers = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let path = entry?.path();
            let Some(id) = path
                .file_name()
                .and_then(|id| id.to_str())
                .and_then(|id| managed_sessions::parse_session_id(id).ok())
            else {
                continue;
            };
            if id == self.id
                || settings::private_directory(&path)?.as_ref() != Some(&path)
                || !live(&path)?
            {
                continue;
            }
            let record = settings::read_object(&path.join(RECORD), &path)?;
            if record.get("exiting") == Some(&Value::Bool(true)) {
                continue;
            }
            let Some(name) = record.get("name").and_then(Value::as_str) else {
                continue;
            };
            peers.push(Peer {
                id,
                path,
                name: name.to_owned(),
                cwd: record
                    .get("cwd")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                socket: record
                    .get("socket")
                    .and_then(Value::as_str)
                    .map(PathBuf::from),
                machine: record
                    .get("machine")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                policy: DeliveryPolicy::from_record(&record),
            });
        }
        peers.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        Ok(peers)
    }

    pub(crate) fn listing(&self, query: &str) -> io::Result<String> {
        let name = self.record.lock().expect("peer registration").name.clone();
        let query = query.trim().to_lowercase();
        let mut listing = format!("This session: {}", safe_text(&name));
        for peer in self.peers()? {
            if !query.is_empty()
                && !peer.name.to_lowercase().contains(&query)
                && !peer.cwd.to_lowercase().contains(&query)
            {
                continue;
            }
            listing.push_str(&format!(
                "\n- {} [{}] · {}",
                safe_text(&peer.name),
                peer.id,
                safe_text(&peer.cwd)
            ));
        }
        if !listing.contains('\n') {
            listing.push_str("\nNo other reachable local sessions.");
        }
        Ok(listing)
    }

    pub(crate) fn mention_completions(
        &self,
        query: &str,
        conflicts: impl Fn(&str) -> bool,
    ) -> Vec<String> {
        if !self.rules.permits_tool("SendMessage") {
            return Vec::new();
        }
        let Ok(peers) = self.peers() else {
            return Vec::new();
        };
        let mut counts = BTreeMap::new();
        for peer in &peers {
            *counts.entry(peer.name.as_str()).or_insert(0) += 1;
        }
        let query = query.to_lowercase();
        peers
            .iter()
            .filter(|peer| peer.name.to_lowercase().starts_with(&query))
            .take(8)
            .map(|peer| {
                let target = if counts[peer.name.as_str()] > 1 || conflicts(&peer.name) {
                    peer.qualified_name()
                } else {
                    peer.name.clone()
                };
                let token = if bare_mention(&target) {
                    target
                } else {
                    json!(target).to_string()
                };
                format!("@{token} ")
            })
            .collect()
    }

    pub(crate) fn mentions(&self, text: &str) -> Option<Mentions> {
        if !self.rules.permits_tool("SendMessage") {
            return None;
        }
        let mut references = mention_references(text).peekable();
        references.peek()?;
        let peers = self.peers().ok()?;
        let mut resolved = Vec::new();
        let mut attachment_text = String::new();
        let mut previous = 0;
        for (span, target) in references {
            let candidates: Vec<_> = peers.iter()
                .filter(|peer| peer.addressed_by(&target))
                .map(|peer| json!({"name":peer.name,"session_id":peer.id,"working_directory":peer.cwd}))
                .collect();
            if candidates.is_empty() {
                continue;
            }
            resolved.push(json!({
                "mention": &text[span.clone()], "ambiguous": candidates.len() > 1, "sessions": candidates,
            }));
            attachment_text.push_str(&text[previous..span.start]);
            attachment_text.push(' ');
            previous = span.end;
        }
        if resolved.is_empty() {
            return None;
        }
        attachment_text.push_str(&text[previous..]);
        let data = json!(resolved)
            .to_string()
            .replace('<', "\\u003c")
            .replace('>', "\\u003e");
        let context = format!(
            "The user mentioned these local sessions. Use the matching session_id as the SendMessage recipient. If a mention is ambiguous, ask which session the user means before sending.\n<peer-mentions>\n{data}\n</peer-mentions>"
        );
        Some(Mentions {
            context,
            attachment_text,
        })
    }
}

pub(super) fn local_machine_id() -> String {
    if let Ok(host) = std::env::var("HOSTNAME")
        && !host.trim().is_empty()
    {
        return host.trim().to_owned();
    }
    #[cfg(unix)]
    if let Ok(name) = std::fs::read_to_string("/etc/hostname")
        && !name.trim().is_empty()
    {
        return name.trim().to_owned();
    }
    "localhost".into()
}

impl Peer {
    pub(super) fn is_remote_machine(&self) -> bool {
        self.machine
            .as_deref()
            .map(str::trim)
            .filter(|machine| !machine.is_empty())
            .is_some_and(|machine| machine != local_machine_id())
    }

    fn qualified_name(&self) -> String {
        format!("{} [{}]", self.name, self.id)
    }

    pub(super) fn addressed_by(&self, target: &str) -> bool {
        target == self.id
            || target == self.name
            || target == self.qualified_name()
            || self.socket.as_deref().is_some_and(|path| {
                target
                    .strip_prefix("uds:")
                    .is_some_and(|target| Path::new(target) == path)
            })
    }
}

fn bare_mention(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn mention_references(text: &str) -> impl Iterator<Item = (Range<usize>, String)> + '_ {
    let mut previous = 0;
    text.match_indices('@').filter_map(move |(start, _)| {
        let boundary = text[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '`'));
        if start < previous || !boundary {
            return None;
        }
        let tail = &text[start + 1..];
        let (target, length) = if tail.starts_with('"') {
            let mut tokens = serde_json::Deserializer::from_str(tail).into_iter::<String>();
            let target = tokens.next()?.ok()?;
            (target, tokens.byte_offset())
        } else if let Some(quoted) = tail.strip_prefix('\'') {
            let (target, _) = quoted.split_once('\'')?;
            (target.to_owned(), target.len() + 2)
        } else {
            let end = tail.find(char::is_whitespace).unwrap_or(tail.len());
            let name =
                tail[..end].trim_end_matches(['.', ',', ';', '!', '?', ':', ')', ']', '}', '`']);
            if !bare_mention(name) {
                return None;
            }
            (name.to_owned(), name.len())
        };
        previous = start + 1 + length;
        Some((start..previous, target))
    })
}
