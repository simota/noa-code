use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

use async_trait::async_trait;
use noa_code_core::{Block, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

use super::{
    Connection, HeldSkills, Server, image_block, invalid, qualified_name, rpc, strip_reserved_meta,
};
use crate::{Approval, ApprovalRequest, PermissionMode, PermissionRules, permissions::Access};

pub const LIST_RESOURCES: &str = "ListMcpResourcesTool";
pub const READ_RESOURCE: &str = "ReadMcpResourceTool";

pub(super) type ResourceEntries = Result<Arc<[Value]>, String>;

pub struct Resources {
    name: String,
    server: Arc<Server>,
    permission_name: String,
    held_skills: Option<HeldSkills>,
}

pub(super) async fn list(connection: &mut Connection) -> io::Result<Vec<Value>> {
    let mut entries = connection.list("resources/list", "resources").await?;
    if entries.iter().any(|entry| {
        entry["name"].as_str().is_none() || !entry["uri"].as_str().is_some_and(valid_resource_uri)
    }) {
        return Err(invalid("MCP server returned an invalid resource entry"));
    }
    entries.retain(|entry| {
        !entry["uri"]
            .as_str()
            .unwrap_or_default()
            .starts_with("ui://")
            && entry["mimeType"] != "text/html;profile=mcp-app"
    });
    Ok(entries)
}

pub fn valid_resource_uri(uri: &str) -> bool {
    let Some((scheme, remainder)) = uri.split_once(':') else {
        return false;
    };
    scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && scheme
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'+' | b'-' | b'.'))
        && !remainder.is_empty()
        && !uri.contains(|ch: char| ch.is_whitespace() || ch.is_control())
}

impl Resources {
    pub(super) fn new(name: &str, server: Arc<Server>) -> Self {
        Self {
            name: name.into(),
            server,
            permission_name: qualified_name(name, "resources"),
            held_skills: None,
        }
    }

    pub fn with_held_skills(mut self, held_skills: &HeldSkills) -> Self {
        self.held_skills = Some(held_skills.clone());
        self
    }

    pub fn entries(&self) -> Result<Arc<[Value]>, String> {
        if !self.server.online() {
            return Err("MCP server disconnected".into());
        }
        let listed = self
            .server
            .resources
            .read()
            .expect("MCP resource inventory")
            .clone()
            .ok_or_else(|| "MCP server no longer lists resources".to_owned())?;
        let Some(held) = &self.held_skills else {
            return listed;
        };
        let skill_files = held.entries(&self.name);
        if skill_files.is_empty() {
            return listed;
        }
        let mut entries = listed.map_or_else(|_| Vec::new(), |entries| entries.to_vec());
        let uri = |entry: &Value| {
            entry["uri"]
                .as_str()
                .expect("validated resource URI")
                .to_owned()
        };
        entries.retain(|entry| {
            let uri = entry["uri"].as_str().expect("validated resource URI");
            held.file(&self.name, uri).is_ok()
        });
        let mut uris: BTreeSet<_> = entries.iter().map(uri).collect();
        entries.extend(
            skill_files
                .into_iter()
                .filter(|file| uris.insert(uri(file))),
        );
        Ok(entries.into())
    }

    pub fn permits_attachment(&self, rules: &PermissionRules) -> bool {
        [self.permission_name.as_str(), READ_RESOURCE]
            .into_iter()
            .all(|name| rules.mcp_rule(name) != Some(Access::Deny))
    }

    async fn read(&self, uri: &str) -> io::Result<Vec<Value>> {
        if !valid_resource_uri(uri) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Expected an absolute MCP resource URI",
            ));
        }
        let expected = self
            .held_skills
            .as_ref()
            .map(|held| held.file(&self.name, uri))
            .transpose()?
            .flatten();
        let response_limit = expected.as_ref().map(|file| file.response_limit(uri));
        let mut reply = rpc(self.server.read_resource(uri, response_limit).await?)?;
        let contents = match reply.get_mut("contents").map(Value::take) {
            Some(Value::Array(contents)) => contents,
            _ => return Err(invalid("MCP server returned no resource contents")),
        };
        if contents.iter().any(|content| {
            !content["uri"].as_str().is_some_and(valid_resource_uri)
                || content["text"].is_string() == content["blob"].is_string()
        }) {
            return Err(invalid("MCP server returned invalid resource content"));
        }
        if let Some(held) = &self.held_skills {
            held.verify_read(&self.name, uri, expected, &contents)
                .await?;
        }
        Ok(contents)
    }

    pub async fn attachment(&self, uri: &str) -> io::Result<Vec<Block>> {
        let contents = self.read(uri).await?;
        let mut blocks = Vec::new();
        for content in contents {
            let title = format!(
                "MCP resource @{}:{}",
                self.name,
                content["uri"].as_str().unwrap_or(uri)
            );
            if let Some(text) = content["text"].as_str() {
                blocks.push(Block::Text(format!("{title}\n{text}")));
            } else if let Some(image) = image_block(&content, "blob") {
                blocks.push(Block::Text(title));
                blocks.push(image);
            } else {
                return Err(invalid("MCP resource has an unsupported binary format"));
            }
        }
        Ok(blocks)
    }

    pub async fn read_ui(&self, uri: &str) -> io::Result<Value> {
        if !uri.starts_with("ui://") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "mcp_read_resource: URI must use the ui:// scheme",
            ));
        }
        let mut contents = self.read(uri).await?;
        for content in &mut contents {
            strip_reserved_meta(content);
        }
        Ok(json!({"contents":contents}))
    }
}

pub fn resource_tools(
    resources: BTreeMap<String, Arc<Resources>>,
    rules: &Arc<PermissionRules>,
    mode: PermissionMode,
    approve: Approval,
) -> Vec<Box<dyn Tool>> {
    let resources = Arc::new(resources);
    [ResourceToolKind::List, ResourceToolKind::Read]
        .into_iter()
        .filter_map(|kind| {
            let tool = ResourceTool {
                kind,
                resources: resources.clone(),
                rules: rules.clone(),
                mode,
                approve,
            };
            (mode != PermissionMode::ReadOnly
                && resources.values().any(|server| {
                    [server.permission_name.as_str(), kind.name()]
                        .into_iter()
                        .all(|name| rules.mcp_rule(name) != Some(Access::Deny))
                }))
            .then(|| Box::new(tool) as Box<dyn Tool>)
        })
        .collect()
}

#[derive(Clone, Copy)]
enum ResourceToolKind {
    List,
    Read,
}

impl ResourceToolKind {
    fn name(self) -> &'static str {
        match self {
            Self::List => LIST_RESOURCES,
            Self::Read => READ_RESOURCE,
        }
    }
}

struct ResourceTool {
    kind: ResourceToolKind,
    resources: Arc<BTreeMap<String, Arc<Resources>>>,
    rules: Arc<PermissionRules>,
    mode: PermissionMode,
    approve: Approval,
}

impl ResourceTool {
    fn access(&self, server: &Resources) -> Access {
        if !server.server.online() {
            return Access::Deny;
        }
        self.rules
            .mcp_access_for([&server.permission_name, self.kind.name()], self.mode)
    }
}

#[async_trait]
impl Tool for ResourceTool {
    fn spec(&self) -> ToolSpec {
        let (description, properties, required) = match self.kind {
            ResourceToolKind::List => (
                "List resources from connected MCP servers. Optionally filter by server name.",
                json!({"server":{"type":"string"}}),
                json!([]),
            ),
            ResourceToolKind::Read => (
                "Read a resource from an MCP server by URI.",
                json!({"server":{"type":"string"},"uri":{"type":"string"}}),
                json!(["server", "uri"]),
            ),
        };
        ToolSpec {
            name: self.kind.name().into(),
            description: description.into(),
            input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        }
    }

    fn available(&self) -> bool {
        self.resources
            .values()
            .any(|server| self.access(server) != Access::Deny)
    }

    fn requires_serial_execution(&self) -> bool {
        true
    }

    async fn run(&self, input: Value, _cx: &ToolContext) -> ToolOutput {
        let Some(input) = input.as_object() else {
            return ToolOutput::error("MCP resource arguments must be an object");
        };
        if input.keys().any(|key| {
            key != "server" && !(matches!(self.kind, ResourceToolKind::Read) && key == "uri")
        }) {
            return ToolOutput::error("Unexpected MCP resource argument");
        }
        let chosen = match input.get("server") {
            Some(Value::String(name)) => match self.resources.get(name) {
                Some(server) => Some(server),
                None => return ToolOutput::error("Unknown or unavailable MCP resource server"),
            },
            None => None,
            _ => return ToolOutput::error("MCP resource server must be a string"),
        };
        let limits = super::output::ResultLimits::current(None);
        match self.kind {
            ResourceToolKind::List => {
                let servers = self.resources.values().filter(|server| {
                    chosen.map_or_else(
                        || self.access(server) != Access::Deny,
                        |chosen| server.name == chosen.name,
                    )
                });
                let mut result = Vec::new();
                for server in servers {
                    if let Err(denied) = self.access(server).check(
                        self.approve,
                        ApprovalRequest::Tool {
                            name: "List MCP resources",
                            target: &server.name,
                        },
                    ) {
                        if chosen.is_some() {
                            return denied;
                        }
                        continue;
                    }
                    let entries = match server.entries() {
                        Ok(entries) => entries,
                        Err(error) => {
                            return ToolOutput::error(format!(
                                "Could not list resources for {}: {error}",
                                server.name
                            ));
                        }
                    };
                    result.extend(entries.iter().cloned().map(|mut entry| {
                        entry["server"] = json!(server.name);
                        entry
                    }));
                }
                limits.success(Value::Array(result).to_string(), None, false, false)
            }
            ResourceToolKind::Read => {
                let (Some(server), Some(uri)) = (chosen, input.get("uri").and_then(Value::as_str))
                else {
                    return ToolOutput::error("MCP resource reading requires a server and a URI");
                };
                let target = format!("{}:{uri}", server.name);
                if let Err(denied) = self.access(server).check(
                    self.approve,
                    ApprovalRequest::Tool {
                        name: "Read MCP resource",
                        target: &target,
                    },
                ) {
                    return denied;
                }
                match server.read(uri).await {
                    Ok(contents) => {
                        let text = json!({"contents":&contents}).to_string();
                        let saved_text = match contents.as_slice() {
                            [item] => item["text"].as_str(),
                            _ => None,
                        };
                        limits.success(text, saved_text, false, false)
                    }
                    Err(error) => ToolOutput::error(error.to_string()),
                }
            }
        }
    }
}
