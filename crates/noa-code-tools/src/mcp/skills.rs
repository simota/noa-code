use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, RwLock, atomic::AtomicBool};
use std::time::Duration;

use async_trait::async_trait;
use noa_code_core::{ToolOutput, decode_base64, frontmatter};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::{Approval, ApprovalRequest, PermissionMode, PermissionRules, permissions::Access};

use super::{Connection, Server, invalid, qualified_name, resources, rpc, timeout};

pub(super) const EXTENSION: &str = "io.modelcontextprotocol/skills";
const MAX_SKILLS: usize = 100;
const MAX_FILES: usize = 512;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

pub(super) type SkillEntries = Result<Vec<Arc<SkillDefinition>>, String>;

pub struct SkillPublication {
    pub name: String,
    pub identity: Option<Value>,
}

pub type SkillPublicationObserver = Box<
    dyn Fn(Vec<SkillPublication>) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send>>
        + Send
        + Sync,
>;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct SkillDefinition {
    name: String,
    description: String,
    frontmatter: Value,
    manifest: Arc<Manifest>,
}

#[derive(Debug, PartialEq, Eq)]
struct Manifest {
    uri: String,
    root_path: Vec<Vec<u8>>,
    files: BTreeMap<String, File>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct File {
    bytes: u64,
    digest: String,
}

impl File {
    pub(super) fn response_limit(&self, uri: &str) -> usize {
        (self.bytes as usize + uri.len()) * 6 + 64 * 1024
    }

    async fn verify(&self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() as u64 != self.bytes || sha256(bytes).await? != self.digest {
            return Err(invalid(
                "MCP skill content does not match its published digest or size",
            ));
        }
        Ok(())
    }
}

impl SkillDefinition {
    fn parse(entry: &Value) -> Option<Self> {
        let uri = entry["uri"].as_str()?;
        let name = entry["frontmatter"]["name"].as_str()?;
        let description = entry["frontmatter"]["description"].as_str()?;
        let manifest = Manifest::parse(uri, &entry["resources"])?;
        if manifest.root().rsplit('/').next() != Some(name) || description.trim().is_empty() {
            return None;
        }
        Some(Self {
            name: name.into(),
            description: description.into(),
            frontmatter: entry["frontmatter"].clone(),
            manifest: Arc::new(manifest),
        })
    }

    fn path(&self) -> &str {
        let root = self.manifest.root();
        root.split_once("://")
            .or_else(|| root.split_once(':'))
            .expect("skill URI")
            .1
            .trim_start_matches('/')
    }

    fn approval_identity(&self, server: &str) -> Value {
        json!({"manifest":self.manifest.encode(server),"frontmatter":self.frontmatter})
    }
}

impl Manifest {
    fn parse(uri: &str, resources: &Value) -> Option<Self> {
        let root = skill_root(uri)?;
        let resources = resources.as_array()?;
        if resources.len() > MAX_FILES {
            return None;
        }
        let mut files = BTreeMap::new();
        let mut total = 0;
        for resource in resources {
            let file_uri = resource["uri"].as_str()?;
            let relative = file_uri.strip_prefix(root)?.strip_prefix('/')?;
            if !resources::valid_resource_uri(file_uri)
                || relative.contains(['?', '#', '\\', '%'])
                || relative
                    .split('/')
                    .any(|part| matches!(part, "" | "." | ".."))
            {
                return None;
            }
            let digest = resource["digest"].as_str()?.strip_prefix("sha256:")?;
            if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            let bytes = resource["size"].as_u64()?;
            total = bytes.checked_add(total)?;
            if total > MAX_BYTES
                || files
                    .insert(
                        file_uri.into(),
                        File {
                            bytes,
                            digest: digest.to_ascii_lowercase(),
                        },
                    )
                    .is_some()
            {
                return None;
            }
        }
        files.contains_key(uri).then(|| Self {
            uri: uri.into(),
            root_path: uri_path(root),
            files,
        })
    }

    fn encode(&self, server: &str) -> Value {
        let files = self.files.iter().map(|(uri, file)| {
            json!({"uri":uri,"size":file.bytes,"digest":format!("sha256:{}",file.digest)})
        }).collect::<Vec<_>>();
        json!({"server":server,"uri":self.uri,"resources":files})
    }

    fn root(&self) -> &str {
        self.uri
            .strip_suffix("/SKILL.md")
            .expect("skill entry point")
    }

    fn contains(&self, uri: &str, path: &[Vec<u8>]) -> bool {
        uri.strip_prefix(self.root())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            || path.starts_with(&self.root_path)
    }
}

fn skill_root(uri: &str) -> Option<&str> {
    let root = uri.strip_suffix("/SKILL.md")?;
    let authority = root
        .split_once("://")
        .and_then(|(_, rest)| rest.split('/').next());
    (resources::valid_resource_uri(uri)
        && !root.contains(['?', '#', '\\'])
        && !authority.is_some_and(|authority| authority.contains('@'))
        && root.rsplit('/').next().is_some_and(valid_name))
    .then_some(root)
}

pub fn valid_skill_uri(uri: &str) -> bool {
    skill_root(uri).is_some()
}

fn uri_path(uri: &str) -> Vec<Vec<u8>> {
    let (scheme, rest) = uri.split_once(':').expect("absolute resource URI");
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut path = vec![scheme.to_ascii_lowercase().into_bytes()];
    let rest = if let Some(rest) = rest.strip_prefix("//") {
        let (authority, rest) = rest.split_once('/').unwrap_or((rest, ""));
        path.push(percent_decode(authority).to_ascii_lowercase());
        rest
    } else {
        path.push(Vec::new());
        rest
    };
    let prefix = path.len();
    for segment in percent_decode(rest).split(|byte| matches!(byte, b'/' | b'\\')) {
        match segment {
            b"" | b"." => {}
            b".." if path.len() > prefix => {
                path.pop();
            }
            b".." => {}
            segment => path.push(segment.to_vec()),
        }
    }
    path
}

fn percent_decode(text: &str) -> Vec<u8> {
    let mut result = Vec::with_capacity(text.len());
    let mut bytes = text.as_bytes();
    let hex = |byte: u8| char::from(byte).to_digit(16).map(|digit| digit as u8);
    while let Some((&byte, tail)) = bytes.split_first() {
        if let [b'%', high, low, rest @ ..] = bytes
            && let (Some(high), Some(low)) = (hex(*high), hex(*low))
        {
            result.push(high << 4 | low);
            bytes = rest;
        } else {
            result.push(byte);
            bytes = tail;
        }
    }
    result
}

type Manifests = BTreeMap<String, BTreeMap<String, Arc<Manifest>>>;

#[derive(Clone, Default)]
pub struct HeldSkills(Arc<RwLock<Manifests>>);

impl HeldSkills {
    pub fn clear(&self) {
        self.0.write().expect("held MCP skills").clear();
    }

    pub fn snapshot(&self) -> Vec<Value> {
        self.0
            .read()
            .expect("held MCP skills")
            .iter()
            .flat_map(|(server, skills)| {
                skills.values().map(move |manifest| manifest.encode(server))
            })
            .collect()
    }

    pub fn restore(&self, saved: &[Value]) -> io::Result<()> {
        let mut manifests = Manifests::new();
        for entry in saved {
            let (Some(server), Some(uri)) = (
                entry["server"]
                    .as_str()
                    .filter(|name| noa_code_core::valid_mcp_name(name)),
                entry["uri"].as_str(),
            ) else {
                return Err(invalid("Invalid saved MCP skill manifest identity"));
            };
            let manifest = Manifest::parse(uri, &entry["resources"])
                .ok_or_else(|| invalid("Invalid saved MCP skill manifest"))?;
            hold(&mut manifests, server, Arc::new(manifest))?;
        }
        *self.0.write().expect("held MCP skills") = manifests;
        Ok(())
    }

    pub(super) fn entries(&self, server: &str) -> Vec<Value> {
        let manifests = self.0.read().expect("held MCP skills");
        manifests
            .get(server)
            .into_iter()
            .flat_map(BTreeMap::values)
            .flat_map(|skill| {
                skill.files.keys().map(move |uri| {
                    let name = uri.strip_prefix(skill.root()).expect("skill file URI");
                    json!({"uri": uri, "name": name.trim_start_matches('/')})
                })
            })
            .collect()
    }

    pub(super) fn file(&self, server: &str, uri: &str) -> io::Result<Option<File>> {
        let manifests = self.0.read().expect("held MCP skills");
        let Some(skills) = manifests.get(server) else {
            return Ok(None);
        };
        let path = uri_path(uri);
        let mut expected = None;
        for skill in skills.values() {
            if skill.contains(uri, &path) {
                let file = skill
                    .files
                    .get(uri)
                    .ok_or_else(|| invalid("MCP skill file is absent from the held manifest"))?;
                if expected.is_some_and(|other| other != file) {
                    return Err(invalid("MCP skill manifests disagree about this file"));
                }
                expected = Some(file);
            }
        }
        Ok(expected.cloned())
    }

    pub(super) async fn verify_read(
        &self,
        server: &str,
        uri: &str,
        expected: Option<File>,
        contents: &[Value],
    ) -> io::Result<()> {
        let current = self.file(server, uri)?;
        if let (Some(expected), Some(current)) = (&expected, &current)
            && expected != current
        {
            return Err(invalid("MCP skill manifest changed during the file read"));
        }
        let Some(file) = expected.or(current) else {
            for content in contents {
                let returned = content["uri"].as_str().expect("validated resource URI");
                if self.file(server, returned)?.is_some() {
                    return Err(invalid(
                        "MCP skill files must be read by their published URI",
                    ));
                }
            }
            return Ok(());
        };
        let [content] = contents else {
            return Err(invalid("MCP skill read must return exactly one file"));
        };
        if content["uri"] != uri {
            return Err(invalid("MCP skill read returned a different file URI"));
        }
        if let Some(text) = content["text"].as_str() {
            return file.verify(text.as_bytes()).await;
        }
        let blob = content["blob"]
            .as_str()
            .filter(|blob| blob.len() as u64 == file.bytes.div_ceil(3) * 4)
            .and_then(decode_base64)
            .ok_or_else(|| invalid("MCP skill returned an invalid binary file"))?;
        file.verify(&blob).await
    }

    fn hold(&self, server: &str, manifest: Arc<Manifest>) -> io::Result<()> {
        hold(
            &mut self.0.write().expect("held MCP skills"),
            server,
            manifest,
        )
    }
}

fn hold(manifests: &mut Manifests, server: &str, manifest: Arc<Manifest>) -> io::Result<()> {
    let skills = manifests.entry(server.to_owned()).or_default();
    let conflicts = |published: &Manifest, held: &Manifest| {
        published.files.iter().any(|(uri, file)| {
            held.contains(uri, &uri_path(uri)) && held.files.get(uri) != Some(file)
        })
    };
    if skills
        .values()
        .any(|held| conflicts(&manifest, held) || conflicts(held, &manifest))
    {
        return Err(invalid(
            "MCP skill files differ from a version already loaded in this conversation",
        ));
    }
    skills.entry(manifest.uri.clone()).or_insert(manifest);
    Ok(())
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn matches_frontmatter(header: &str, expected: &Value) -> bool {
    let Some(expected) = expected.as_object() else {
        return false;
    };
    let fields = || {
        header.lines().filter(|line| {
            let text = line.trim_start();
            !text.is_empty() && !text.starts_with('#')
        })
    };
    let indentation = |line: &str| line.len() - line.trim_start().len();
    let Some(indent) = fields().map(indentation).min() else {
        return false;
    };
    let mut names = BTreeSet::new();
    for line in fields().filter(|line| indentation(line) == indent) {
        let Some((name, raw)) = line.trim_start().split_once(':') else {
            return false;
        };
        let name = name.trim().trim_matches(['\'', '"']);
        let raw = raw.split_once('#').map_or(raw, |(value, _)| value).trim();
        let Some(value) = expected.get(name).filter(|_| names.insert(name)) else {
            return false;
        };
        let matches = match value {
            Value::String(value) => frontmatter::scalar_field(header, name).is_some_and(|actual| {
                if matches!(raw, ">" | "|") {
                    return format!("{}\n", actual.trim_end_matches('\n')) == *value;
                }
                let string = raw.starts_with(['\'', '"'])
                    || !(raw.is_empty()
                        || raw == "~"
                        || serde_json::from_str::<Value>(raw).is_ok());
                string && actual == *value
            }),
            Value::Array(value) => {
                frontmatter::structured_list_field(header, name).as_ref() == Some(value)
            }
            Value::Object(value) => {
                frontmatter::structured_map_field(header, name).as_ref() == Some(value)
            }
            Value::Null => matches!(raw, "" | "~" | "null"),
            value => serde_json::from_str::<Value>(raw)
                .as_ref()
                .is_ok_and(|actual| actual == value),
        };
        if !matches {
            return false;
        }
    }
    names.len() == expected.len()
}

pub(super) async fn list(connection: &mut Connection) -> io::Result<Vec<Arc<SkillDefinition>>> {
    if !connection.supports_skills {
        return Ok(Vec::new());
    }
    let mut uris = BTreeSet::new();
    Ok(connection
        .list("skills/list", "skills")
        .await?
        .iter()
        .filter_map(SkillDefinition::parse)
        .filter(|skill| uris.insert(skill.manifest.uri.clone()))
        .take(MAX_SKILLS)
        .map(Arc::new)
        .collect())
}

fn named(entries: &[Arc<SkillDefinition>]) -> Vec<(String, &Arc<SkillDefinition>)> {
    let mut counts = BTreeMap::<&str, usize>::new();
    for entry in entries {
        *counts.entry(&entry.name).or_default() += 1;
    }
    let mut names: Vec<_> = entries
        .iter()
        .map(|entry| {
            let name = if counts[entry.name.as_str()] == 1 {
                entry.name.clone()
            } else {
                entry.path().to_owned()
            };
            (name, entry)
        })
        .collect();
    names.sort_by(|a, b| (&a.0, &a.1.manifest.uri).cmp(&(&b.0, &b.1.manifest.uri)));
    let mut aliases = BTreeSet::new();
    for (name, _) in &mut names {
        let base = name.clone();
        for index in 2.. {
            if aliases.insert(name.clone()) {
                break;
            }
            *name = format!("{base}-{index}");
        }
    }
    names
}

pub(super) async fn publish(
    server: &str,
    entries: SkillEntries,
    previous: &[Arc<SkillDefinition>],
    observe: Option<&SkillPublicationObserver>,
) -> SkillEntries {
    let mut entries = entries?;
    let Some(observe) = observe else {
        return Ok(entries);
    };
    let named_entries = named(&entries);
    let mut publication: Vec<_> = named_entries
        .iter()
        .map(|(name, skill)| SkillPublication {
            name: name.clone(),
            identity: Some(skill.approval_identity(server)),
        })
        .collect();
    publication.extend(entries.iter().map(|skill| SkillPublication {
        name: skill.manifest.uri.clone(),
        identity: Some(skill.approval_identity(server)),
    }));
    for (name, old) in named(previous) {
        if let Some((current_name, current)) = named_entries
            .iter()
            .find(|(_, current)| current.manifest.uri == old.manifest.uri)
            && *current_name != name
            && current.as_ref() != old.as_ref()
        {
            publication.push(SkillPublication {
                name,
                identity: Some(current.approval_identity(server)),
            });
        }
    }
    observe(publication)
        .await
        .map_err(|error| format!("Cannot update MCP skill approvals: {error}"))?;
    for entry in &mut entries {
        if let Some(unchanged) = previous.iter().find(|old| old.as_ref() == entry.as_ref()) {
            *entry = unchanged.clone();
        }
    }
    Ok(entries)
}

pub struct Skill {
    pub name: String,
    pub description: String,
    definition: Arc<SkillDefinition>,
    server: Arc<Server>,
    by_uri: bool,
}

#[derive(Debug)]
struct SkillChanged;

impl std::fmt::Display for SkillChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(
            "MCP skill changed since discovery. Reconnect the server to reload its skills.",
        )
    }
}

impl std::error::Error for SkillChanged {}

#[async_trait]
pub trait SkillSource: Send + Sync {
    fn choices(&self) -> Vec<(String, String)>;
    fn supports_uri_lookup(&self) -> bool {
        false
    }
    async fn invoke(&self, name: &str, arguments: &str, input: &Value) -> Option<ToolOutput>;
}

fn permission_names(server: &str, name: &str) -> [String; 3] {
    [
        qualified_name(server, name),
        qualified_name(server, "*"),
        format!("{server}:{name}"),
    ]
}

fn permitted(
    rules: &PermissionRules,
    server: &str,
    name: &str,
    command: &str,
    arguments: &str,
) -> bool {
    let [qualified, wildcard, canonical] = permission_names(server, name);
    let names = [command, &qualified, &wildcard, &canonical];
    rules.mcp_rule(&format!("mcp__{server}")) != Some(Access::Deny)
        && rules.mcp_rule(resources::READ_RESOURCE) != Some(Access::Deny)
        && rules.skill_access(&names, arguments) != Access::Deny
        && rules.skill_access(&names, "") != Access::Deny
}

async fn get(server: &Server, uri: &str) -> io::Result<Option<SkillDefinition>> {
    let result = rpc(server
        .request(
            "skills/get",
            json!({"uri":uri}),
            timeout("MCP_TIMEOUT", 30_000),
        )
        .await?)?;
    Ok(SkillDefinition::parse(&result["skill"]).filter(|skill| skill.manifest.uri == uri))
}

async fn publish_refresh(
    server: &Server,
    uri: &str,
    name: &str,
    current: Option<&SkillDefinition>,
) -> io::Result<()> {
    let mut names = BTreeSet::from([uri.to_owned(), name.to_owned()]);
    if let Ok(entries) = &mut *server.skills.write().expect("MCP skill inventory") {
        let changed = |old: &SkillDefinition| old.manifest.uri == uri && Some(old) != current;
        names.extend(
            named(entries)
                .into_iter()
                .filter(|(_, entry)| changed(entry))
                .map(|(name, _)| name),
        );
        entries.retain(|old| !changed(old));
    }
    if let Some(observe) = &server.observe_skills {
        let identity = current.map(|skill| skill.approval_identity(&server.name));
        observe(
            names
                .into_iter()
                .map(|name| SkillPublication {
                    name,
                    identity: identity.clone(),
                })
                .collect(),
        )
        .await?;
    }
    Ok(())
}

impl Skill {
    pub(super) fn inventory(server: &Arc<Server>) -> Vec<Self> {
        if !server.online() {
            return Vec::new();
        }
        let skills = server.skills.read().expect("MCP skill inventory");
        named(skills.as_deref().unwrap_or_default())
            .into_iter()
            .map(|(name, definition)| Self {
                name,
                description: definition.description.clone(),
                definition: definition.clone(),
                server: server.clone(),
                by_uri: false,
            })
            .collect()
    }

    pub(super) async fn by_uri(
        server: &Arc<Server>,
        uri: &str,
        rules: &PermissionRules,
        command: &str,
        arguments: &str,
    ) -> io::Result<Self> {
        let name = skill_root(uri)
            .and_then(|root| root.rsplit('/').next())
            .ok_or_else(|| invalid("Invalid MCP skill entry point URI"))?;
        if !permitted(rules, &server.name, name, command, arguments) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("MCP skill /{command} is denied by permissions"),
            ));
        }
        let _publication = server.skill_publication.lock().await;
        let current = get(server, uri).await?;
        publish_refresh(server, uri, uri, current.as_ref()).await?;
        let definition = current.ok_or_else(|| {
            invalid("MCP server returned an invalid skill entry for the requested URI")
        })?;
        Ok(Self {
            name: uri.to_owned(),
            description: definition.description.clone(),
            definition: Arc::new(definition),
            server: server.clone(),
            by_uri: true,
        })
    }

    pub fn user_invocable(&self) -> bool {
        self.definition.frontmatter["user-invocable"] != false
    }

    pub fn model_invocable(&self) -> bool {
        self.definition.frontmatter["disable-model-invocation"] != true
    }

    pub fn server_name(&self) -> &str {
        &self.server.name
    }

    pub fn approval_identity(&self) -> Value {
        self.definition.approval_identity(&self.server.name)
    }

    pub fn nested(&self, held: &HeldSkills) -> bool {
        let manifest = &self.definition.manifest;
        let ancestor = |other: &Manifest| {
            other.uri != manifest.uri && other.contains(&manifest.uri, &uri_path(&manifest.uri))
        };
        self.server
            .skills
            .read()
            .expect("MCP skill inventory")
            .as_deref()
            .unwrap_or_default()
            .iter()
            .any(|entry| ancestor(&entry.manifest))
            || held
                .0
                .read()
                .expect("held MCP skills")
                .get(&self.server.name)
                .is_some_and(|skills| skills.values().any(|entry| ancestor(entry)))
    }

    pub fn permitted(&self, rules: &PermissionRules, command: &str, arguments: &str) -> bool {
        permitted(
            rules,
            &self.server.name,
            &self.definition.name,
            command,
            arguments,
        )
    }

    pub async fn authorize(
        &self,
        rules: &PermissionRules,
        options: SkillApproval<'_>,
        input: &Value,
    ) -> Result<(), ToolOutput> {
        let [qualified, wildcard, canonical] =
            permission_names(&self.server.name, &self.definition.name);
        let names = [options.command, &qualified, &wildcard, &canonical];
        if !self.model_invocable() || !self.permitted(rules, options.command, options.arguments) {
            return Err(ToolOutput::rejected(
                "MCP skill invocation is disabled by permissions",
            ));
        }
        let (access, can_remember) =
            rules.mcp_skill_access(&names, options.arguments, options.policy);
        let target = format!("{} {}", options.command, options.arguments);
        let replacement = access
            .check_input(
                options.approve,
                ApprovalRequest::McpSkill {
                    target: target.trim_end(),
                    remember: options.remember.filter(|_| can_remember),
                },
                input,
            )
            .await?;
        if replacement.is_some_and(|replacement| replacement.input != *input) {
            return Err(ToolOutput::rejected(
                "MCP skill approval cannot change the invocation",
            ));
        }
        Ok(())
    }

    pub async fn load(&self, held: &HeldSkills) -> io::Result<String> {
        self.load_with_grant(held, || Ok(())).await
    }

    pub async fn load_with_grant(
        &self,
        held: &HeldSkills,
        save_grant: impl FnOnce() -> io::Result<()> + Send,
    ) -> io::Result<String> {
        let _publication = self.server.skill_publication.lock().await;
        if !self.by_uri
            && !self
                .server
                .skills
                .read()
                .expect("MCP skill inventory")
                .as_ref()
                .is_ok_and(|entries| {
                    named(entries).into_iter().any(|(name, entry)| {
                        name == self.name && Arc::ptr_eq(entry, &self.definition)
                    })
                })
        {
            return Err(invalid(
                "MCP skill catalog changed during approval. Invoke the skill again.",
            ));
        }
        let manifest = &self.definition.manifest;
        let current = get(&self.server, &manifest.uri).await?;
        if current.as_ref() != Some(&self.definition) {
            publish_refresh(&self.server, &manifest.uri, &self.name, current.as_ref()).await?;
            return Err(io::Error::new(io::ErrorKind::InvalidData, SkillChanged));
        }
        let file = &manifest.files[&manifest.uri];
        let asset = rpc(self
            .server
            .read_resource(&manifest.uri, Some(file.response_limit(&manifest.uri)))
            .await?)?;
        let Some([contents]) = asset["contents"].as_array().map(Vec::as_slice) else {
            return Err(invalid("MCP skill returned an invalid entry point"));
        };
        if contents["uri"] != manifest.uri {
            return Err(invalid("MCP skill returned a different entry point"));
        }
        let text = contents["text"]
            .as_str()
            .filter(|_| contents.get("blob").is_none())
            .ok_or_else(|| invalid("MCP skill entry point must be UTF-8 text"))?;
        file.verify(text.as_bytes()).await?;
        let (header, body) = frontmatter::frontmatter(text)
            .ok_or_else(|| invalid("MCP skill frontmatter is missing"))?;
        if !matches_frontmatter(header, &self.definition.frontmatter) {
            return Err(invalid(
                "MCP skill frontmatter differs from its published metadata",
            ));
        }
        held.hold(&self.server.name, manifest.clone())?;
        save_grant()?;
        if manifest.files.len() == 1 {
            return Ok(body.to_owned());
        }
        Ok(format!(
            "Skill directory: {} on MCP server {}. Use ListMcpResourcesTool to find files \
             and ReadMcpResourceTool with this server and the full URI to read them.\n\n{body}",
            manifest.root(),
            self.server.name
        ))
    }
}

pub struct SkillApproval<'a> {
    pub command: &'a str,
    pub arguments: &'a str,
    pub approve: Approval,
    pub remember: Option<&'a Arc<AtomicBool>>,
    pub policy: SkillApprovalPolicy<'a>,
}

pub struct SkillApprovalPolicy<'a> {
    pub user_settings: Option<&'a std::path::Path>,
    pub allow_all_versions: bool,
    pub version_rule: &'a str,
    pub mode: PermissionMode,
    pub bypass_available: bool,
    pub nested: bool,
}

pub async fn sha256(bytes: &[u8]) -> io::Result<String> {
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("shasum");
        command.args(["-a", "256"]);
        command
    } else {
        Command::new("sha256sum")
    };
    let result = async {
        let mut child = command
            .env_remove("MCP_CLIENT_SECRET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child.stdin.take().expect("piped SHA-256 input");
        input.write_all(bytes).await?;
        drop(input);
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(Duration::from_secs(5), result)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "SHA-256 hash timed out"))??;
    let digest = output
        .stdout
        .split(|byte| *byte == b' ')
        .next()
        .unwrap_or_default();
    if !output.status.success() || digest.len() != 64 || !digest.iter().all(u8::is_ascii_hexdigit) {
        return Err(io::Error::other("Cannot compute SHA-256 hash"));
    }
    Ok(String::from_utf8(digest.to_vec())
        .expect("hex SHA-256 digest")
        .to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_nested_manifests_must_agree_and_keep_their_server_identity_on_restore() {
        let parent = "skill://outer/SKILL.md";
        let nested = "skill://outer/inner/SKILL.md";
        let file = |uri: &str, digest: &str| json!({"uri":uri,"size":1,"digest":format!("sha256:{}",digest.repeat(64))});
        let manifest = |uri, files| Arc::new(Manifest::parse(uri, &files).unwrap());
        let held = HeldSkills::default();
        held.hold(
            "docs",
            manifest(parent, json!([file(parent, "a"), file(nested, "b")])),
        )
        .unwrap();
        held.hold("docs", manifest(nested, json!([file(nested, "b")])))
            .unwrap();
        assert!(
            held.hold("docs", manifest(nested, json!([file(nested, "c")])))
                .is_err()
        );
        held.hold("other", manifest(nested, json!([file(nested, "c")])))
            .unwrap();
        let snapshot = held.snapshot();
        held.clear();
        assert!(held.file("docs", nested).unwrap().is_none());
        held.restore(&snapshot).unwrap();
        assert_eq!(
            held.file("docs", nested).unwrap().unwrap().digest,
            "b".repeat(64)
        );
        assert_eq!(
            held.file("other", nested).unwrap().unwrap().digest,
            "c".repeat(64)
        );
        assert!(
            held.file("docs", "skill://outer/inner/unlisted.txt")
                .is_err()
        );
        assert!(
            held.file("docs", "skill://outer/elsewhere/../inner/SKILL.md")
                .is_err()
        );
    }
}
