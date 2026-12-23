use std::collections::VecDeque;
use std::fmt::Write;
use std::sync::{Arc, Mutex};

use noa_code_core::{Block, Message, Role, ToolResultPart};
use noa_code_tools::output_pattern::{OutputMatch, OutputPattern};
use reqwest::Url;
use serde_json::Value;

use super::{clip_with_ellipsis, safe_text, strip_terminal_escapes};

pub(crate) const KEY: &str = "footerLinksRegexes";
const MAX_BADGES: usize = 5;
const MAX_URL_BYTES: usize = 2048;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Badge {
    pub(super) label: String,
    pub(super) url: String,
}

#[derive(Clone)]
pub(crate) struct Shared(Arc<Mutex<State>>);

impl Shared {
    pub(crate) fn new<'a>(values: impl Iterator<Item = &'a Value>) -> Option<Self> {
        let rules: Vec<_> = values.filter_map(Rule::parse).collect();
        (!rules.is_empty()).then(|| {
            Self(Arc::new(Mutex::new(State {
                rules,
                pending: VecDeque::new(),
                badges: VecDeque::new(),
            })))
        })
    }

    pub(crate) fn observe(&self, message: &Message, displayed: Option<&str>) {
        let mut state = self.0.lock().expect("footer links");
        if let Some(displayed) = displayed {
            state.observe_text(displayed);
            return;
        }
        for block in &message.blocks {
            match block {
                Block::Text(text) if message.role == Role::Assistant => state.observe_text(text),
                Block::ToolResult { content, parts, .. } => {
                    state.observe_text(content);
                    for part in parts {
                        if let ToolResultPart::Text(text) = part {
                            state.observe_text(text);
                        }
                    }
                }
                Block::Opaque { raw, .. } => state.observe_web_result(raw),
                _ => (),
            }
        }
    }

    pub(crate) fn finish(&self, complete: bool) {
        self.0.lock().expect("footer links").finish(complete);
    }

    pub(crate) fn clear(&self) {
        let mut state = self.0.lock().expect("footer links");
        state.pending.clear();
        state.badges.clear();
    }

    pub(super) fn badges(&self) -> Vec<Badge> {
        self.0
            .lock()
            .expect("footer links")
            .badges
            .iter()
            .cloned()
            .collect()
    }

    pub(super) fn observe_stream(&self, event: &Value) {
        let event_type = event["type"].as_str();
        match event_type {
            Some("result") => {
                if let Some(command) = event["local_command"].as_str() {
                    if matches!(command, "clear" | "reset" | "new") {
                        self.clear();
                    }
                    return;
                }
                self.finish(event["subtype"] == "success" && event["is_error"] != true);
            }
            Some("assistant" | "user") if event["parent_tool_use_id"].is_null() => {
                let mut state = self.0.lock().expect("footer links");
                for block in event["message"]["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("text") if event_type == Some("assistant") => {
                            if let Some(text) = block["text"].as_str() {
                                state.observe_text(text);
                            }
                        }
                        Some("tool_result") => {
                            let content = &block["content"];
                            if let Some(text) = content.as_str() {
                                state.observe_text(text);
                            }
                            for part in content.as_array().into_iter().flatten() {
                                if part["type"] == "text"
                                    && let Some(text) = part["text"].as_str()
                                {
                                    state.observe_text(text);
                                }
                            }
                        }
                        _ => state.observe_web_result(block),
                    }
                }
            }
            _ => (),
        }
    }
}

struct State {
    rules: Vec<Rule>,
    pending: VecDeque<Badge>,
    badges: VecDeque<Badge>,
}

impl State {
    fn finish(&mut self, complete: bool) {
        let pending = std::mem::take(&mut self.pending);
        if complete {
            for badge in pending {
                insert_badge(&mut self.badges, badge);
            }
        }
    }

    fn observe_web_result(&mut self, raw: &Value) {
        let content = &raw["content"];
        match raw["type"].as_str() {
            Some("web_search_tool_result") => {
                for result in content.as_array().into_iter().flatten() {
                    for field in ["title", "url"] {
                        if let Some(text) = result[field].as_str() {
                            self.observe_text(text);
                        }
                    }
                }
            }
            Some("web_fetch_tool_result") => {
                if let Some(url) = content["url"].as_str() {
                    self.observe_text(url);
                }
                let source = &content["content"]["source"];
                if source["type"] == "text"
                    && let Some(text) = source["data"].as_str()
                {
                    self.observe_text(text);
                }
            }
            _ => (),
        }
    }

    fn observe_text(&mut self, text: &str) {
        let mut newest: Vec<((usize, usize), Badge)> = Vec::new();
        for (rule_index, rule) in self.rules.iter().enumerate() {
            for (offset, badge) in rule.matches(text) {
                let order = (offset, rule_index);
                if let Some(duplicate) = newest.iter().position(|(_, entry)| entry.url == badge.url)
                {
                    if newest[duplicate].0 > order {
                        continue;
                    }
                    newest.remove(duplicate);
                }
                let index = newest.partition_point(|(prior, _)| *prior <= order);
                newest.insert(index, (order, badge));
                if newest.len() > MAX_BADGES {
                    newest.remove(0);
                }
            }
        }
        for (_, badge) in newest {
            insert_badge(&mut self.pending, badge);
        }
    }
}

fn insert_badge(badges: &mut VecDeque<Badge>, badge: Badge) {
    badges.retain(|earlier| earlier.url != badge.url);
    if badges.len() == MAX_BADGES {
        badges.pop_front();
    }
    badges.push_back(badge);
}

struct Rule {
    pattern: OutputPattern,
    destination: Template,
    origin: Url,
    label: Option<Template>,
}

impl Rule {
    fn parse(value: &Value) -> Option<Self> {
        if value.get("type")?.as_str()? != "regex" {
            return None;
        }
        let pattern = OutputPattern::new(value.get("pattern")?.as_str()?).ok()?;
        let url = value.get("url")?.as_str()?;
        let origin = parse_url(url)?;
        let authority = url.find("://")? + 3;
        let origin_end = url[authority..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |index| authority + index);
        let destination = Template::parse(url, &pattern, |offset| {
            if offset < origin_end {
                return false;
            }
            let prefix = &url[origin_end..offset];
            !prefix.contains('#')
                && prefix.split_once('?').is_none_or(|(_, query)| {
                    query
                        .rsplit('&')
                        .next()
                        .is_some_and(|pair| pair.contains('='))
                })
        })?;
        let label = match value.get("label") {
            Some(label) => Some(Template::parse(label.as_str()?, &pattern, |_| true)?),
            None => None,
        };
        Some(Self {
            pattern,
            destination,
            origin,
            label,
        })
    }

    fn matches<'a>(&'a self, text: &'a str) -> impl Iterator<Item = (usize, Badge)> + 'a {
        self.pattern.matches(text).filter_map(move |matched| {
            let (start, full) = matched.entire();
            if full.is_empty() {
                return None;
            }
            let destination = self.destination.expand(&matched, true)?;
            let url = parse_url(&destination)?;
            if url.scheme() != self.origin.scheme()
                || url.host_str() != self.origin.host_str()
                || url.port_or_known_default() != self.origin.port_or_known_default()
                || url.as_str().len() > MAX_URL_BYTES
            {
                return None;
            }
            let label = self.label.as_ref().map_or_else(
                || Some(full.to_owned()),
                |label| label.expand(&matched, false),
            )?;
            let label = safe_text(&strip_terminal_escapes(&label));
            let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
            let label = clip_with_ellipsis(&label, 28);
            (!label.is_empty()).then(|| {
                (
                    start,
                    Badge {
                        label,
                        url: url.into(),
                    },
                )
            })
        })
    }
}

fn parse_url(raw: &str) -> Option<Url> {
    if raw.len() > MAX_URL_BYTES
        || raw
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || ch == '\\')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(
        url.scheme(),
        "https"
            | "http"
            | "vscode"
            | "vscode-insiders"
            | "cursor"
            | "windsurf"
            | "zed"
            | "jetbrains"
            | "idea"
            | "slack"
            | "linear"
            | "notion"
            | "figma"
    ) && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

struct Template(Vec<Part>);

enum Part {
    Literal(String),
    Group(String),
}

impl Template {
    fn parse(
        source: &str,
        pattern: &OutputPattern,
        valid_position: impl Fn(usize) -> bool,
    ) -> Option<Self> {
        let mut remaining = source;
        let mut parts = Vec::new();
        while let Some((prefix, capture)) = remaining.split_once('{') {
            let offset = source.len() - remaining.len() + prefix.len();
            let (name, tail) = capture.split_once('}')?;
            if !valid_position(offset) || !pattern.has_group(name) {
                return None;
            }
            parts.push(Part::Literal(prefix.to_owned()));
            parts.push(Part::Group(name.to_owned()));
            remaining = tail;
        }
        parts.push(Part::Literal(remaining.to_owned()));
        Some(Self(parts))
    }

    fn expand(&self, matched: &OutputMatch<'_>, encode: bool) -> Option<String> {
        let mut output = String::new();
        for part in &self.0 {
            match part {
                Part::Literal(text) => output.push_str(text),
                Part::Group(name) => {
                    let text = matched.group(name)?;
                    if encode {
                        for byte in text.bytes() {
                            if byte.is_ascii_alphanumeric()
                                || matches!(byte, b'-' | b'_' | b'.' | b'~')
                            {
                                output.push(char::from(byte));
                            } else {
                                write!(output, "%{byte:02X}").expect("write to string");
                            }
                            if output.len() > MAX_URL_BYTES {
                                return None;
                            }
                        }
                    } else {
                        output.push_str(text);
                    }
                }
            }
        }
        Some(output)
    }
}

#[cfg(test)]
mod tests {
    use noa_code_core::Provider;
    use serde_json::json;

    use super::*;

    #[test]
    fn footer_links_encode_captures_and_require_a_literal_url_origin() {
        let value = |url: &str| {
            json!({
                "type": "regex", "pattern": "(?<id>[^ ]+)", "url":url
            })
        };
        for url in [
            "https://{id}.example/path",
            "https://site.example/?{id}=literal",
            "https://site.example/#{id}",
            "https://user@site.example/{id}",
            "file://site.example/{id}",
            "https://site.example/{missing}",
        ] {
            assert!(Rule::parse(&value(url)).is_none(), "{url}");
        }

        let rule = Rule::parse(&value("https://site.example/issue/{id}?q={id}")).unwrap();
        let (_, badge) = rule.matches("é/@other.example?").next().unwrap();
        assert_eq!(
            badge.url,
            "https://site.example/issue/%C3%A9%2F%40other.example%3F?q=%C3%A9%2F%40other.example%3F"
        );
        let editor = Rule::parse(&value("vscode://file/path/{id}")).unwrap();
        assert_eq!(
            editor.matches("a.rs").next().unwrap().1.url,
            "vscode://file/path/a.rs"
        );
        assert!(rule.matches(&"界".repeat(400)).next().is_none());
    }

    #[test]
    fn footer_links_publish_the_latest_five_only_when_the_turn_finishes() {
        let links = Shared::new(std::iter::once(&json!({
            "type": "regex",
            "pattern": "BUG-(?<id>[0-9]+)",
            "url": "https://tracker.example/{id}",
            "label": "Ticket {id}",
        })))
        .unwrap();
        links.observe(
            &Message {
                role: Role::User,
                blocks: vec![Block::Text("BUG-80".into())],
            },
            None,
        );
        links.observe(
            &Message {
                role: Role::Assistant,
                blocks: vec![
                    Block::Opaque {
                        provider: Provider::Anthropic,
                        raw: json!({"type":"web_fetch_tool_result","content":{
                            "url":"https://page.example",
                            "content":{"source":{"type":"text","data":"BUG-0 BUG-1"}}
                        }}),
                    },
                    Block::Text("BUG-2 BUG-3 BUG-4 BUG-5 BUG-6 BUG-2".into()),
                ],
            },
            None,
        );
        assert!(links.badges().is_empty());
        links.finish(true);
        assert_eq!(
            links
                .badges()
                .iter()
                .map(|badge| badge.label.as_str())
                .collect::<Vec<_>>(),
            ["Ticket 3", "Ticket 4", "Ticket 5", "Ticket 6", "Ticket 2"]
        );
        links.observe(
            &Message {
                role: Role::Assistant,
                blocks: vec![Block::Text("BUG-90".into())],
            },
            None,
        );
        links.finish(false);
        assert!(
            links
                .badges()
                .iter()
                .all(|badge| badge.label != "Ticket 90")
        );
        links.clear();
        assert!(links.badges().is_empty());
    }
}
