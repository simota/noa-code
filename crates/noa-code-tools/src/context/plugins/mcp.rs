use std::io::{self, ErrorKind};
use std::path::Path;

use serde::Deserialize;
use serde::de::{MapAccess, Visitor};
use serde_json::{Map, Value};

use crate::PermissionRules;

use super::components::component_path;
use super::manifest::{optional_configuration, optional_object, read_configuration, read_object};

struct OrderedServers(Vec<(String, Value)>);

impl<'de> Deserialize<'de> for OrderedServers {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ServersVisitor;

        impl<'de> Visitor<'de> for ServersVisitor {
            type Value = OrderedServers;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an MCP server map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut servers = Vec::new();
                while let Some(server) = map.next_entry()? {
                    servers.push(server);
                }
                Ok(OrderedServers(servers))
            }
        }

        deserializer.deserialize_map(ServersVisitor)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum McpComponent {
    Inline(OrderedServers),
    Path(String),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum McpComponents {
    Multiple(Vec<McpComponent>),
    Single(McpComponent),
}

impl Default for McpComponents {
    fn default() -> Self {
        Self::Multiple(Vec::new())
    }
}

#[derive(Deserialize)]
struct ManifestMcpComponents {
    #[serde(rename = "mcpServers", default)]
    components: McpComponents,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum McpConfigFile {
    Wrapped {
        #[serde(rename = "mcpServers")]
        servers: OrderedServers,
    },
    Flat(OrderedServers),
}

pub(super) fn mcp_components(
    root: &Path,
    manifest: Option<&str>,
    rules: &PermissionRules,
    project_mcp: bool,
) -> io::Result<Vec<(String, Value)>> {
    let external = |path: &Path| {
        project_mcp
            && path
                .canonicalize()
                .is_ok_and(|resolved| !resolved.starts_with(root))
    };
    let unwrap_file = |raw: &str| match serde_json::from_str::<McpConfigFile>(raw)? {
        McpConfigFile::Wrapped { servers } => Ok(servers.0),
        McpConfigFile::Flat(servers) if !servers.0.iter().any(|(key, _)| key == "mcpServers") => {
            Ok(servers.0)
        }
        McpConfigFile::Flat(_) => Err(io::Error::new(
            ErrorKind::InvalidData,
            "plugin file requires a mcpServers object",
        )),
    };
    let mut servers = Vec::new();
    let default = root.join(".mcp.json");
    if !external(&default)
        && let Some(raw) = optional_configuration(root, &default, rules)?
    {
        servers.extend(unwrap_file(&raw)?);
    }
    let Some(manifest) = manifest else {
        return Ok(servers);
    };
    let manifest: ManifestMcpComponents = serde_json::from_str(manifest)?;
    let components = match manifest.components {
        McpComponents::Multiple(components) => components,
        McpComponents::Single(component) => vec![component],
    };
    for component in components {
        match component {
            McpComponent::Inline(component) => servers.extend(component.0),
            McpComponent::Path(relative) => {
                let path = match component_path(root, "mcpServers", &relative) {
                    Ok(path) => path,
                    Err(_) if project_mcp => continue,
                    Err(error) => return Err(error),
                };
                if !project_mcp
                    || path.extension().is_some_and(|ext| ext == "json") && !external(&path)
                {
                    servers.extend(unwrap_file(&read_configuration(root, &path, rules)?)?);
                }
            }
        }
    }
    Ok(servers)
}

pub(super) fn json_components(
    root: &Path,
    default: &str,
    kind: &str,
    config: Option<&Value>,
    rules: &PermissionRules,
) -> io::Result<Vec<Map<String, Value>>> {
    let mut objects = Vec::new();
    let unwrap_file = |mut object: Map<String, Value>| match object.remove(kind) {
        Some(Value::Object(contents)) => Ok(contents),
        None if matches!(kind, "mcpServers" | "lspServers") => Ok(object),
        None if kind == "hooks" && object.contains_key("modules") => Ok(Map::new()),
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("plugin file requires a {kind} object"),
        )),
    };
    let default = root.join(default);
    if let Some(object) = optional_object(root, &default, rules)? {
        objects.push(unwrap_file(object)?);
    }
    let entries = match config {
        Some(Value::Array(entries)) => entries.as_slice(),
        Some(entry) => std::slice::from_ref(entry),
        None => &[],
    };
    for entry in entries {
        match entry {
            Value::Object(object) => objects.push(object.clone()),
            Value::String(relative) => {
                let path = component_path(root, kind, relative)?;
                objects.push(unwrap_file(read_object(root, &path, rules)?)?);
            }
            _ => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    format!("plugin {kind} requires paths or objects"),
                ));
            }
        }
    }
    Ok(objects)
}
