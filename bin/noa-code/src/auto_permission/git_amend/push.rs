use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::{Repository, valid_oid};
use serde_json::Value;

pub(super) fn accepted_tips(trace: &[u8]) -> BTreeSet<&str> {
    let mut packets = PushPackets::default();
    for line in trace.split(|byte| *byte == b'\n') {
        packets.accept(line);
    }
    packets.tips
}

pub(super) fn accepted_tips_by_repository<'a>(
    trace: &'a [u8],
    repositories: &BTreeMap<PathBuf, Repository>,
) -> BTreeMap<Repository, BTreeSet<&'a str>> {
    let mut worktrees = BTreeMap::new();
    let mut active = BTreeMap::<String, RunningPush<'a>>::new();
    let mut accepted = BTreeMap::<Repository, BTreeSet<&'a str>>::new();
    for line in trace.split(|byte| *byte == b'\n') {
        if line.starts_with(b"{") {
            let Ok(event) = serde_json::from_slice::<Value>(line) else {
                for push in active.values_mut() {
                    push.ambiguous = true;
                }
                continue;
            };
            let Some(sid) = event["sid"].as_str() else {
                continue;
            };
            match event["event"].as_str() {
                Some("def_repo") if event["repo"].as_u64() == Some(1) => {
                    if let Some(root) = event["worktree"].as_str() {
                        worktrees.insert(sid.to_owned(), PathBuf::from(root));
                    }
                }
                Some("cmd_name") if event["name"] == "push" => {
                    let ambiguous = !active.is_empty();
                    for push in active.values_mut() {
                        push.ambiguous = true;
                    }
                    active.insert(
                        sid.to_owned(),
                        RunningPush {
                            ambiguous,
                            packets: PushPackets::default(),
                        },
                    );
                }
                Some("atexit") => {
                    let root = worktrees.remove(sid);
                    if let Some(push) = active.remove(sid)
                        && !push.ambiguous
                        && let Some(repository) =
                            root.as_ref().and_then(|root| repositories.get(root))
                    {
                        accepted
                            .entry(repository.clone())
                            .or_default()
                            .extend(push.packets.tips);
                    }
                }
                _ => {}
            }
        } else if let Some(push) = active.values_mut().next()
            && !push.ambiguous
        {
            push.packets.accept(line);
        }
    }
    accepted
}

struct RunningPush<'a> {
    ambiguous: bool,
    packets: PushPackets<'a>,
}

#[derive(Default)]
struct PushPackets<'a> {
    exchanges: BTreeMap<&'a str, Exchange<'a>>,
    tips: BTreeSet<&'a str>,
}

impl<'a> PushPackets<'a> {
    fn accept(&mut self, line: &'a [u8]) {
        let Some((identity, direction, body)) = packet(line) else {
            return;
        };
        let exchange = self.exchanges.entry(identity).or_default();
        if direction == '>' {
            exchange.send(body);
        } else {
            exchange.receive(body, &mut self.tips);
        }
    }
}

fn packet(line: &[u8]) -> Option<(&str, char, &str)> {
    let (_, source) = std::str::from_utf8(line).ok()?.split_once(' ')?;
    let (location, message) = source.split_once(' ')?;
    location.strip_prefix("pkt-line.c:")?.parse::<u32>().ok()?;
    let (sender, body) = message
        .trim_start()
        .strip_prefix("packet:")?
        .trim_start()
        .split_once(' ')?;
    let direction = sender.chars().next_back()?;
    let identity = sender.strip_suffix(['>', '<'])?;
    matches!(identity, "push" | "send-pack").then_some((identity, direction, body))
}

#[derive(Default)]
struct Exchange<'a> {
    requested: BTreeMap<&'a str, &'a str>,
    submitted: bool,
    unpacked: bool,
    accepted: Vec<&'a str>,
    last_tip: Option<&'a str>,
}

impl<'a> Exchange<'a> {
    fn send(&mut self, body: &'a str) {
        if self.submitted {
            return;
        }
        if body == "0000" {
            self.submitted = !self.requested.is_empty();
        } else if let Some((reference, oid)) = requested_update(body) {
            self.requested.insert(reference, oid);
        }
    }

    fn receive(&mut self, body: &'a str, tips: &mut BTreeSet<&'a str>) {
        if !self.submitted {
            return;
        }
        if !self.unpacked {
            if body == "unpack ok" {
                self.unpacked = true;
            } else {
                *self = Self::default();
            }
            return;
        }
        if let Some(reference) = body.strip_prefix("ok ") {
            self.finish_ref();
            self.last_tip = self.requested.get(reference).copied();
        } else if body.starts_with("ng ") {
            self.finish_ref();
        } else if let Some(oid) = body.strip_prefix("option new-oid ") {
            if self.last_tip.is_some() {
                self.last_tip = valid_oid(oid).then_some(oid);
            }
        } else if body == "0000" {
            self.finish_ref();
            tips.extend(self.accepted.drain(..));
            *self = Self::default();
        } else if !body.starts_with("option ") {
            *self = Self::default();
        }
    }

    fn finish_ref(&mut self) {
        if let Some(oid) = self
            .last_tip
            .take()
            .filter(|oid| oid.bytes().any(|byte| byte != b'0'))
        {
            self.accepted.push(oid);
        }
    }
}

fn requested_update(body: &str) -> Option<(&str, &str)> {
    let command = body.split_once("\\0").map_or(body, |(head, _)| head);
    let (old, rest) = command.split_once(' ')?;
    let (new, reference) = rest.split_once(' ')?;
    (valid_oid(old)
        && valid_oid(new)
        && old.len() == new.len()
        && reference.starts_with("refs/")
        && !reference.contains(char::is_whitespace))
    .then_some((reference, new))
}
