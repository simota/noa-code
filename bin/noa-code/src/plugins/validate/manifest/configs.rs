use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use reqwest::Url;
use serde_json::{Value, json};

use super::super::{FileReport, Kind, Reader, Report, child_type};
use super::fields::expected;
use super::paths::{path_values, relative};

pub(in crate::plugins::validate) struct ConfigFile<'a> {
    pub kind: Kind,
    pub relative: &'a str,
}

const CONFIGS: [(Kind, &str, &str); 3] = [
    (Kind::Hooks, "hooks", "hooks/hooks.json"),
    (Kind::Mcp, "mcpServers", ".mcp.json"),
    (Kind::Lsp, "lspServers", ".lsp.json"),
];

pub(in crate::plugins::validate) fn external_configs(
    document: &Value,
) -> impl Iterator<Item = ConfigFile<'_>> {
    CONFIGS.into_iter().flat_map(|(kind, key, default)| {
        std::iter::once(ConfigFile {
            kind,
            relative: default,
        })
        .chain(
            path_values(document.get(key))
                .into_iter()
                .map(move |(_, path)| ConfigFile {
                    kind,
                    relative: path,
                }),
        )
    })
}

pub(in crate::plugins::validate) fn config_files(
    reader: Reader<'_>,
    root: &Path,
    manifest: &Path,
    document: &Value,
    report: &mut Report,
) -> io::Result<bool> {
    let mut inventory = Inventory::default();
    for host in document["network"]["hosts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if !host.contains(|ch: char| ch.is_control() || ch.is_whitespace() || "/@?#".contains(ch)) {
            inventory
                .hosts
                .entry(host.to_owned())
                .or_default()
                .push(json!({"type":"declared"}));
        }
    }
    let mut visited = BTreeSet::new();
    for config in external_configs(document) {
        let path = Path::new(config.relative);
        if path.extension().is_none_or(|extension| extension != "json")
            || (!relative(config.relative, false)
                && !CONFIGS
                    .iter()
                    .any(|(_, _, default)| config.relative == *default))
            || !visited.insert((config.kind, path))
            || !child_type(root, path)?.is_some_and(|typ| typ.is_file())
        {
            continue;
        }
        let path = root.join(path);
        let mut file = FileReport::new(&path, config.kind);
        match serde_json::from_str(&reader.text(&path)?) {
            Ok(value) => config_object(&value, config.kind, document, &mut file, &mut inventory),
            Err(error) => file.error("json", format!("Invalid JSON syntax: {error}")),
        }
        if file.has_findings() {
            report.contents.push(file);
        }
    }
    for (kind, key, _) in CONFIGS {
        let mut file = FileReport::new(manifest, kind);
        let inline = &document[key];
        for value in inline
            .as_array()
            .map_or_else(|| vec![inline], |values| values.iter().collect())
        {
            if value.is_object() {
                config_object(value, kind, document, &mut file, &mut inventory);
            }
        }
        if file.has_findings() {
            report.contents.push(file);
        }
    }
    if let Some(provides) = report.provides.as_mut() {
        provides["hooks"] = json!(inventory.hooks);
        provides["mcpServers"] = json!(inventory.mcp.into_values().collect::<Vec<_>>());
        provides["lspServers"] = json!(inventory.lsp.into_values().collect::<Vec<_>>());
        for monitor in provides["monitors"].as_array().into_iter().flatten() {
            inventory
                .unread
                .push(json!({"kind":"monitors","name":monitor["name"],"reason":"process"}));
        }
        for key in ["skills", "commands"] {
            for name in provides[key].as_array().into_iter().flatten() {
                inventory
                    .unread
                    .push(json!({"kind":key,"name":name,"reason":"process"}));
            }
        }
        report.hosts = Some(json!({
            "named":inventory.hosts.into_iter().map(|(host,sources)| json!({"host":host,"sources":sources})).collect::<Vec<_>>(),
            "unread":inventory.unread, "declared":{"plugin":document["network"].get("hosts").is_some(),"servers":[]}
        }));
    }
    Ok(inventory.remote)
}

#[derive(Default)]
struct Inventory {
    hooks: Vec<Value>,
    mcp: BTreeMap<String, Value>,
    lsp: BTreeMap<String, Value>,
    hosts: BTreeMap<String, Vec<Value>>,
    unread: Vec<Value>,
    remote: bool,
}

fn config_object(
    value: &Value,
    kind: Kind,
    document: &Value,
    report: &mut FileReport,
    inventory: &mut Inventory,
) {
    let key = match kind {
        Kind::Hooks => "hooks",
        Kind::Mcp => "mcpServers",
        Kind::Lsp => "lspServers",
        _ => unreachable!("only configuration files are passed here"),
    };
    let Some(object) = value.get(key).unwrap_or(value).as_object() else {
        report.error(key, "Expected an object");
        return;
    };
    for (name, value) in object {
        let label = format!("{key}.{name}");
        match kind {
            Kind::Hooks => {
                let Some(groups) = value.as_array() else {
                    report.error(label, "Expected an array of hook matchers");
                    continue;
                };
                for (index, group) in groups.iter().enumerate() {
                    let Some(entries) = group["hooks"].as_array() else {
                        report.error(
                            format!("{label}.{index}.hooks"),
                            "Expected an array of hook handlers",
                        );
                        continue;
                    };
                    for entry in entries {
                        let Some(kind) = entry["type"].as_str() else {
                            report.error(
                                format!("{label}.{index}.hooks"),
                                "A hook handler requires a type",
                            );
                            continue;
                        };
                        inventory.hooks.push(json!({"event":name,"type":kind}));
                        inventory.remote |= matches!(kind, "http" | "streamable-http");
                        if kind == "command" {
                            if !entry["command"].is_string() {
                                report.error(
                                    format!("{label}.{index}.hooks"),
                                    "A command hook requires a command",
                                );
                            }
                            inventory
                                .unread
                                .push(json!({"kind":"hooks","name":name,"reason":"process"}));
                        }
                    }
                }
            }
            Kind::Mcp => mcp(name, value, document, report, inventory),
            Kind::Lsp => {
                expected(
                    report,
                    &format!("{label}.command"),
                    value.get("command"),
                    "string",
                );
                if value["command"].is_string() {
                    inventory.lsp.insert(name.clone(), json!({"name":name}));
                }
            }
            _ => unreachable!(),
        }
    }
}

fn mcp(
    name: &str,
    value: &Value,
    document: &Value,
    report: &mut FileReport,
    inventory: &mut Inventory,
) {
    let field = format!("mcpServers.{name}");
    let kind = value["type"].as_str().unwrap_or("stdio");
    match kind {
        "stdio" => {
            expected(
                report,
                &format!("{field}.command"),
                value.get("command"),
                "string",
            );
            if value["command"].is_string() {
                inventory.mcp.insert(
                    name.to_owned(),
                    json!({"name":name,"type":"stdio","target":value["command"],"args":[]}),
                );
                inventory
                    .unread
                    .push(json!({"kind":"mcpServers","name":name,"reason":"process"}));
            }
        }
        "http" | "streamable-http" | "sse" | "ws" => {
            if let Some(helper) = value.get("headersHelper") {
                let path = format!("{field}.headersHelper");
                match helper.as_str() {
                    Some(command) if command.contains("${user_config.") => {
                        report.error(path, "headersHelper cannot reference user_config");
                    }
                    Some(command) if !command.trim().is_empty() => {}
                    _ => report.error(path, "headersHelper must be a nonempty command string"),
                }
            }
            let raw = value["url"].as_str();
            inventory.remote |= !raw.is_some_and(|url| url.trim().is_empty());
            let Some(raw) = raw else {
                report.error(format!("{field}.url"), "url is not a valid absolute URL");
                return;
            };
            let target = if raw.trim().is_empty() {
                String::new()
            } else {
                let Some(mut url) = Url::parse(raw).ok().filter(|url| url.host_str().is_some())
                else {
                    report.error(format!("{field}.url"), "url is not a valid absolute URL");
                    return;
                };
                let host = url.host_str().expect("validated URL host");
                let loopback = host == "localhost"
                    || host
                        .trim_matches(['[', ']'])
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|address| address.is_loopback());
                if matches!(url.scheme(), "http" | "ws") && !loopback {
                    report.warn(
                        format!("{field}.url"),
                        format!("url uses {}:// to a non-loopback host", url.scheme()),
                    );
                }
                inventory
                    .hosts
                    .entry(host.to_owned())
                    .or_default()
                    .push(json!({"type":"mcp","name":name}));
                let _ = url.set_username("");
                let _ = url.set_password(None);
                url.set_query(None);
                url.set_fragment(None);
                String::from(url)
            };
            inventory.mcp.insert(
                name.to_owned(),
                json!({"name":name,"type":kind,"target":target}),
            );
        }
        _ => report.error(format!("{field}.type"), "Invalid MCP server type"),
    }
    check_user_config(value, &field, document, name, report);
}

fn check_user_config(
    value: &Value,
    path: &str,
    manifest: &Value,
    server: &str,
    report: &mut FileReport,
) {
    match value {
        Value::String(text) => {
            for tail in text.split("${user_config.").skip(1) {
                if let Some((key, _)) = tail.split_once('}')
                    && manifest["userConfig"].get(key).is_none()
                    && !manifest["channels"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|channel| {
                            channel["server"] == server && channel["userConfig"].get(key).is_some()
                        })
                {
                    report.error(path, format!("Undeclared userConfig option: {key}"));
                }
            }
        }
        Value::Object(items) => {
            for (key, value) in items {
                check_user_config(value, &format!("{path}.{key}"), manifest, server, report);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                check_user_config(item, &format!("{path}[{index}]"), manifest, server, report);
            }
        }
        _ => {}
    }
}
