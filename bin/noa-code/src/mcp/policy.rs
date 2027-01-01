use reqwest::Url;
use serde_json::{Map, Value};

use super::{expand, expand_environment, withheld_from_remote_servers};

pub(super) const BLOCKED: &str =
    "Blocked by enterprise policy (allowedMcpServers/deniedMcpServers)";

#[derive(Clone, Default)]
pub(super) struct Rules {
    allow: Option<Vec<Rule>>,
    deny: Vec<Rule>,
}

#[derive(Clone)]
enum Rule {
    Name(String),
    Command(Vec<String>),
    Url(UrlPattern),
}

impl Rules {
    pub fn add(&mut self, layer: &Map<String, Value>, trusted: bool) {
        if let Some(list) = layer.get("allowedMcpServers").and_then(Value::as_array) {
            let allow = self.allow.get_or_insert_with(Vec::new);
            if trusted {
                allow.extend(list.iter().filter_map(Rule::parse));
            }
        }
        if let Some(list) = layer.get("deniedMcpServers").and_then(Value::as_array) {
            self.deny.extend(list.iter().filter_map(Rule::parse));
        }
    }

    pub fn allows(&self, name: &str, definition: &Value) -> bool {
        self.allows_with(name, name, definition, expand)
    }

    pub fn allows_with(
        &self,
        name: &str,
        label: &str,
        definition: &Value,
        expand: impl Fn(&str, bool) -> Result<String, String>,
    ) -> bool {
        if self.allow.is_none() && self.deny.is_empty() {
            return true;
        }
        let transport = super::remote_kind(definition).ok().flatten();
        let remote = transport.is_some();
        let url = transport.and_then(|transport| {
            let url = expand(definition["url"].as_str()?, true).ok()?;
            transport.endpoint(&url).ok()
        });
        let command = (!remote)
            .then(|| {
                let args = match definition.get("args") {
                    Some(args) => args.as_array()?.as_slice(),
                    None => &[],
                };
                std::iter::once(&definition["command"])
                    .chain(args)
                    .map(|part| expand(part.as_str()?, false).ok())
                    .collect::<Option<Vec<_>>>()
            })
            .flatten();
        let matches = |rule: &Rule| match rule {
            Rule::Name(expected) => name == expected || label == expected,
            Rule::Command(argv) => command.as_ref() == Some(argv),
            Rule::Url(pattern) => url.as_ref().is_some_and(|url| pattern.matches(url)),
        };
        if self.deny.iter().any(matches) {
            return false;
        }
        self.allow.as_ref().is_none_or(|rules| {
            let require_endpoint = rules.iter().any(|rule| match rule {
                Rule::Command(_) => !remote,
                Rule::Url(_) => remote,
                Rule::Name(_) => false,
            });
            rules
                .iter()
                .any(|rule| !(require_endpoint && matches!(rule, Rule::Name(_))) && matches(rule))
        })
    }
}

impl Rule {
    fn parse(value: &Value) -> Option<Self> {
        let expand_pattern = |value, remote| {
            expand_environment(
                value,
                |variable| remote && withheld_from_remote_servers(variable),
                false,
                |_| None,
                |variable| Err(format!("MCP rule environment variable {variable} is unset")),
            )
        };
        let entry = value.as_object()?;
        if entry.len() != 1 {
            return None;
        }
        if let Some(label) = value["serverName"].as_str() {
            (!label.is_empty() && label.trim() == label).then(|| Self::Name(label.to_owned()))
        } else if let Some(parts) = value["serverCommand"].as_array() {
            let argv = parts
                .iter()
                .map(|part| expand_pattern(part.as_str()?, false).ok())
                .collect::<Option<Vec<_>>>()?;
            (!argv.is_empty()).then_some(Self::Command(argv))
        } else {
            let url = expand_pattern(value["serverUrl"].as_str()?, true).ok()?;
            UrlPattern::parse(&url).map(Self::Url)
        }
    }
}

#[derive(Clone)]
struct UrlPattern {
    scheme: String,
    host: String,
    port: Port,
    suffix: Option<String>,
}

#[derive(Clone)]
enum Port {
    Any,
    Default,
    Exact(u16),
}

impl UrlPattern {
    fn parse(pattern: &str) -> Option<Self> {
        let (scheme, target) = pattern.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "http" | "https" | "ws" | "wss" | "*") {
            return None;
        }
        let boundary = target.find(['/', '?', '#']).unwrap_or(target.len());
        let (authority, suffix) = target.split_at(boundary);
        let path = suffix.split(['?', '#']).next().unwrap_or_default();
        let port_start = if authority.starts_with('[') {
            let end = authority.find(']')? + 1;
            authority[end..].starts_with(':').then_some(end)
        } else {
            authority.rfind(':')
        };
        let (host, port) = match port_start {
            Some(start) => {
                let (host, port) = authority.split_at(start);
                let port = match &port[1..] {
                    "*" => Port::Any,
                    port => Port::Exact(port.parse().ok()?),
                };
                (host, port)
            }
            None if authority.contains('*') => (authority, Port::Any),
            None => (authority, Port::Default),
        };
        if host.is_empty() || host.contains(['@', '#', '\\']) {
            return None;
        }
        let host = if host.contains('*') {
            host.trim_end_matches('.').to_ascii_lowercase()
        } else {
            Url::parse(&format!("https://{host}"))
                .ok()?
                .host_str()?
                .trim_end_matches('.')
                .to_owned()
        };
        let suffix = if path.is_empty() {
            None
        } else {
            let url = Url::parse(&format!("https://unused.invalid{path}")).ok()?;
            Some(url.path().trim_end_matches('/').to_owned())
        };
        Some(Self {
            scheme,
            host,
            port,
            suffix,
        })
    }

    fn matches(&self, url: &Url) -> bool {
        let port = match self.port {
            Port::Any => true,
            Port::Default => url.port().is_none(),
            Port::Exact(port) => url.port_or_known_default() == Some(port),
        };
        (self.scheme == "*" || self.scheme == url.scheme())
            && url
                .host_str()
                .is_some_and(|host| wildcard(&self.host, host.trim_end_matches('.')))
            && port
            && self.suffix.as_ref().is_none_or(|suffix| {
                wildcard(suffix, url.path().trim_end_matches('/'))
                    || suffix.ends_with('*') && wildcard(suffix, url.path())
            })
    }
}

fn wildcard(pattern: &str, value: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == value;
    };
    let mut parts = rest.split('*');
    let suffix = parts.next_back().expect("split always has a suffix");
    let Some(mut middle) = value
        .strip_prefix(prefix)
        .and_then(|value| value.strip_suffix(suffix))
    else {
        return false;
    };
    for part in parts {
        let Some(index) = middle.find(part) else {
            return false;
        };
        middle = &middle[index + part.len()..];
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn websocket_server_admission_checks_scheme_host_and_path() {
        let mut rules = Rules::default();
        rules.add(json!({
            "allowedMcpServers":[{"serverName":"fixture"},{"serverUrl":"wss://*.example.invalid/mcp/*"}],
            "deniedMcpServers":[{"serverUrl":"wss://blocked.example.invalid/mcp/*"}]
        }).as_object().unwrap(), true);
        for (url, expected) in [
            ("wss://tools.example.invalid/mcp/v1", true),
            ("ws://tools.example.invalid/mcp/v1", false),
            ("wss://tools.example.invalid/other/v1", false),
            ("wss://blocked.example.invalid/mcp/v1", false),
            ("https://tools.example.invalid/mcp/v1", false),
        ] {
            assert_eq!(
                rules.allows("fixture", &json!({"type":"ws","url":url})),
                expected
            );
        }
    }

    #[test]
    fn endpoint_rules_take_precedence_over_names_and_denies_override_allows() {
        let mut rules = Rules::default();
        rules.add(
            json!({
                "allowedMcpServers": [
                    {"serverName":"demo"},
                    {"serverCommand":["sh","run.sh"]},
                    {"serverUrl":"https://*.example.test/v1/*"},
                ],
                "deniedMcpServers": [{"serverUrl":"https://blocked.example.test:*"}],
            })
            .as_object()
            .unwrap(),
            true,
        );

        assert!(rules.allows("demo", &json!({"command":"sh","args":["run.sh"]})));
        assert!(!rules.allows("demo", &json!({"command":"sh","args":["other.sh"]})));
        for (url, allowed) in [
            ("https://TOOL.example.test:8443/v1/tool", true),
            ("https://tool.example.test./v1/tool", true),
            ("https://tool.example.test/V1/tool", false),
            ("https://blocked.example.test:8443/v1/tool", false),
            ("https://example.test/v1/tool", false),
        ] {
            for kind in ["http", "streamable-http"] {
                assert_eq!(
                    rules.allows("demo", &json!({"type":kind,"url":url})),
                    allowed,
                    "{kind} {url}"
                );
            }
        }
        let pattern = UrlPattern::parse("https://tool.example.test").unwrap();
        assert!(pattern.matches(&Url::parse("https://tool.example.test:443/api").unwrap()));
        assert!(!pattern.matches(&Url::parse("https://tool.example.test:8443/api").unwrap()));
        let pattern = UrlPattern::parse("HTTPS://tool.example.test/private").unwrap();
        assert!(
            pattern.matches(&Url::parse("https://tool.example.test/private/?attempt=1").unwrap())
        );
        assert!(!pattern.matches(&Url::parse("https://tool.example.test/private/other").unwrap()));
        let pattern = UrlPattern::parse("http://127.1/a/../b").unwrap();
        assert!(pattern.matches(&Url::parse("http://127.0.0.1/b").unwrap()));
    }

    #[test]
    fn missing_endpoint_variables_do_not_bypass_deny_rules() {
        let mut rules = Rules::default();
        rules.add(
            json!({"deniedMcpServers":[{"serverUrl":"https://blocked.example.test"}]})
                .as_object()
                .unwrap(),
            true,
        );
        assert!(!rules.allows(
            "demo",
            &json!({"type":"http","url":"https://blocked.example.test/${NOA_MCP_FIXTURE_UNSET_PATH}"})
        ));
        assert!(
            Rule::parse(
                &json!({"serverUrl":"https://blocked.example.test/${NOA_MCP_FIXTURE_UNSET_PATH}"})
            )
            .is_none()
        );
    }
}
