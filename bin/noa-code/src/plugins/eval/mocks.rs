use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use clap::Args;
use noa_code_core::file_lock::FileLock;
use noa_code_tools::mcp::{qualified_name, valid_name};
use noa_code_tools::output_pattern::OutputPattern;
use serde_json::{Map, Value, json};

use super::cases::{children, markdown, optional_text};

mod agent;
pub(super) use agent::Recording;

const CONFIG: &str = "server.json";
const CALLS: &str = "calls.jsonl";
const ABORT: &str = "abort.json";
const MAX_TEXT: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Servers(BTreeMap<String, Server>);

#[derive(Default)]
struct Server {
    tools: BTreeMap<String, Mock>,
    inventory: BTreeMap<String, Value>,
    shared: Option<(Vec<String>, Mock)>,
}

#[derive(Clone)]
struct Mock {
    body: String,
    fixtures: PathBuf,
    expect: Map<String, Value>,
    kind: Kind,
}

#[derive(Clone)]
enum Kind {
    Fixed { error: bool },
    Agent { abort_when: Option<String> },
}

pub(super) struct Abort {
    server: String,
    tool: String,
    reason: String,
}

impl Abort {
    pub fn json(&self) -> Value {
        json!({"server": self.server, "tool": self.tool, "reason": self.reason})
    }

    fn load(path: &Path, bytes: &[u8]) -> Result<Self, String> {
        let value: Value = serde_json::from_slice(bytes).map_err(io_error)?;
        let field = |key: &str| required_text(&value, key, path);
        Ok(Self {
            server: field("server")?,
            tool: field("tool")?,
            reason: field("reason")?,
        })
    }

    fn publish(&self, directory: &Path) -> std::io::Result<()> {
        let source = directory.join(format!("{}-abort.tmp", self.server));
        fs::write(&source, serde_json::to_vec(&self.json())?)?;
        fs::rename(source, directory.join(ABORT))
    }

    fn read(directory: &Path) -> Result<Option<Self>, String> {
        let path = directory.join(ABORT);
        match fs::read(&path) {
            Ok(bytes) => Self::load(&path, &bytes).map(Some),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io_error(error)),
        }
    }

    async fn wait(directory: &Path) -> Result<Self, String> {
        let mut interval = tokio::time::interval(Duration::from_millis(25));
        loop {
            interval.tick().await;
            if let Some(abort) = Self::read(directory)? {
                return Ok(abort);
            }
        }
    }
}

pub(super) struct Invocation {
    pub config: PathBuf,
    pub tools: Vec<String>,
    directory: PathBuf,
    agents: agent::Servers,
}

impl Servers {
    pub fn load(suite: &Path, case: &Path) -> Result<Self, String> {
        let mut servers = Self::default();
        servers.overlay(&suite.join("mocks"))?;
        if case != suite {
            servers.overlay(&case.join("mocks"))?;
        }
        servers.0.retain(|_, server| {
            if let Some((tools, mock)) = server.shared.take() {
                for tool in tools {
                    server.tools.entry(tool).or_insert_with(|| mock.clone());
                }
            }
            !server.tools.is_empty()
        });
        Ok(servers)
    }

    fn overlay(&mut self, directory: &Path) -> Result<(), String> {
        if !optional_directory(directory)? {
            return Ok(());
        }
        for dir in children(directory)? {
            let name = dir.file_name().and_then(|name| name.to_str());
            if name.is_some_and(|name| name.starts_with('.')) || !optional_directory(&dir)? {
                continue;
            }
            let name = name
                .filter(|name| valid_name(name) && !name.contains("__"))
                .ok_or_else(|| format!("Invalid mock server name in {}", dir.display()))?;
            self.0.entry(name.into()).or_default().overlay(&dir)?;
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn answers(&self, name: &str) -> bool {
        self.0.iter().any(|(server, entry)| {
            name.strip_prefix("mcp__").is_some_and(|name| {
                entry.tools.keys().any(|tool| {
                    let mocked = format!("{server}__{tool}");
                    name == mocked
                        || name.starts_with("plugin_") && name.ends_with(&format!("_{mocked}"))
                })
            })
        })
    }

    pub fn all_plugin_servers(&self, declared: &BTreeMap<String, BTreeSet<&str>>) -> bool {
        !self.is_empty() && self.0.keys().all(|name| declared.contains_key(name))
    }

    pub fn stage(
        &self,
        binary: &Path,
        directory: &Path,
        declared: &BTreeMap<String, BTreeSet<&str>>,
        with: bool,
    ) -> Result<Option<Invocation>, String> {
        let mut servers = Map::new();
        let mut tools = Vec::new();
        let mut agents = agent::Servers::new();
        let environment = super::MODEL_AUTH_ENV
            .iter()
            .map(|&name| (name.to_owned(), json!("")))
            .collect::<Map<_, _>>();
        for (name, server) in &self.0 {
            let aliases = match declared.get(name) {
                Some(plugins) if with => plugins
                    .iter()
                    .map(|plugin| format!("plugin_{plugin}_{name}"))
                    .collect(),
                Some(_) => continue,
                None => vec![name.clone()],
            };
            for alias in aliases {
                fs::create_dir_all(directory).map_err(io_error)?;
                let definition = directory.join(format!("{alias}.mock"));
                let definition_file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&definition)
                    .map_err(|error| format!("Cannot prepare MCP mock {alias}: {error}"))?;
                serde_json::to_writer(definition_file, &server.json()).map_err(io_error)?;
                servers.insert(
                    alias.clone(),
                    json!({
                        "type":"stdio",
                        "command":binary,
                        "args":["plugin","eval","__mock-server",alias,definition],
                        "env":environment,
                    }),
                );
                tools.extend(server.tools.keys().map(|name| qualified_name(&alias, name)));
                for (tool, mock) in &server.tools {
                    if let Kind::Agent { abort_when } = &mock.kind {
                        let origin = mock
                            .fixtures
                            .parent()
                            .and_then(Path::parent)
                            .expect("mocks directory");
                        agents.entry(alias.clone()).or_default().insert(
                            tool.clone(),
                            agent::Definition {
                                origin: origin.to_owned(),
                                server: name.clone(),
                                abort_when: abort_when.clone(),
                            },
                        );
                    }
                }
            }
        }
        if servers.is_empty() {
            return Ok(None);
        }
        let config = directory.join(CONFIG);
        serde_json::to_writer(
            File::create(&config).map_err(io_error)?,
            &json!({"mcpServers":servers}),
        )
        .map_err(io_error)?;
        Ok(Some(Invocation {
            config,
            tools,
            directory: directory.into(),
            agents,
        }))
    }
}

impl Invocation {
    pub async fn serve<F>(
        &self,
        limit: usize,
        recordings: &mut Vec<Recording>,
        judge: impl Fn(String) -> F,
    ) -> Result<std::convert::Infallible, String>
    where
        F: Future<Output = Result<String, String>>,
    {
        agent::serve(&self.directory, &self.agents, limit, recordings, judge).await
    }

    pub fn calls(&self) -> Result<String, String> {
        match fs::read_to_string(self.directory.join(CALLS)) {
            Ok(text) => Ok(text),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(io_error(error)),
        }
    }

    pub fn abort(&self) -> Result<Option<Abort>, String> {
        Abort::read(&self.directory)
    }

    pub async fn wait_for_abort(&self) -> Result<Abort, String> {
        Abort::wait(&self.directory).await
    }
}

fn optional_directory(path: &Path) -> Result<bool, String> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "Mock directories cannot be symlinks: {}",
            path.display()
        )),
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("Cannot inspect {}: {error}", path.display())),
    }
}

fn inventory(file: &Path, source: &str) -> Result<BTreeMap<String, Value>, String> {
    let data: Value = serde_json::from_str(source)
        .map_err(|error| format!("Invalid mock tool inventory {}: {error}", file.display()))?;
    let tools = data
        .get("result")
        .map_or(&data, |result| result)
        .get("tools")
        .unwrap_or(&data)
        .as_array()
        .ok_or_else(|| format!("Expected a tools array in {}", file.display()))?;
    let mut result = BTreeMap::new();
    for tool in tools {
        let name = tool["name"]
            .as_str()
            .filter(|name| valid_name(name))
            .ok_or_else(|| format!("Expected a tool name in {}", file.display()))?;
        if !tool["inputSchema"].is_object() {
            return Err(format!(
                "Expected inputSchema for {name} in {}",
                file.display()
            ));
        }
        if result.insert(name.to_owned(), tool.clone()).is_some() {
            return Err(format!("Duplicate tool {name} in {}", file.display()));
        }
    }
    Ok(result)
}

impl Server {
    fn overlay(&mut self, directory: &Path) -> Result<(), String> {
        for file in children(directory)? {
            let inventory_file = file.file_name().is_some_and(|name| name == "_tools.json");
            if !inventory_file && file.extension().is_none_or(|ext| ext != "md") {
                continue;
            }
            let Some(text) = optional_text(directory, &file)? else {
                continue;
            };
            if inventory_file {
                self.inventory = inventory(&file, &text)?;
                continue;
            }
            let tool = file
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|name| valid_name(name))
                .ok_or_else(|| format!("Invalid mock tool name in {}", file.display()))?;
            if tool == "_server" {
                self.shared = Some(
                    shared_mock(&text, directory)
                        .map_err(|error| format!("{}: {error}", file.display()))?,
                );
                continue;
            }
            let mock = Mock::load(&text, directory.join("fixtures"))
                .map_err(|error| format!("{}: {error}", file.display()))?;
            self.tools.insert(tool.into(), mock);
        }
        Ok(())
    }

    fn json(&self) -> Value {
        let tools: Map<_, _> = self.tools.iter().map(|(name, mock)| {
            let kind = match &mock.kind {
                Kind::Fixed { error } => json!({"type":"fixed","error":error}),
                Kind::Agent { .. } => json!({"type":"agent"}),
            };
            (name.clone(), json!({"body":mock.body,"fixtures":mock.fixtures,"expect":mock.expect,"kind":kind}))
        }).collect();
        json!({"tools":tools,"inventory":self.inventory})
    }

    fn from_file(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(io_error)?;
        let value: Value =
            serde_json::from_reader(std::io::BufReader::new(file)).map_err(io_error)?;
        let tools = value["tools"]
            .as_object()
            .ok_or("Missing mock tools")?
            .iter()
            .map(|(name, mock)| {
                Ok::<_, String>((
                    name.clone(),
                    Mock {
                        body: required_text(mock, "body", path)?,
                        fixtures: PathBuf::from(required_text(mock, "fixtures", path)?),
                        expect: mock["expect"]
                            .as_object()
                            .cloned()
                            .ok_or("Expected a mock expect mapping")?,
                        kind: match mock["kind"]["type"].as_str() {
                            Some("agent") => Kind::Agent { abort_when: None },
                            Some("fixed") => Kind::Fixed {
                                error: mock["kind"]["error"]
                                    .as_bool()
                                    .ok_or("Expected a mock error flag")?,
                            },
                            _ => return Err("Expected a mock type".into()),
                        },
                    },
                ))
            })
            .collect::<Result<_, _>>()?;
        let inventory = value["inventory"]
            .as_object()
            .ok_or("Missing mock inventory")?
            .clone()
            .into_iter()
            .collect();
        Ok(Self {
            tools,
            inventory,
            shared: None,
        })
    }

    fn inventory(&self) -> Vec<Value> {
        self.tools
            .keys()
            .map(|tool| {
                self.inventory.get(tool).cloned().unwrap_or_else(|| {
                    json!({
                        "name": tool,
                        "description": format!("Mock response for {tool}"),
                        "inputSchema": {"type":"object","additionalProperties":true},
                    })
                })
            })
            .collect()
    }
}

fn shared_mock(text: &str, directory: &Path) -> Result<(Vec<String>, Mock), String> {
    let (mut fields, body) = markdown(text)?;
    let names = fields.remove("tools").ok_or("_server.md requires tools")?;
    let names = names
        .as_array()
        .filter(|names| !names.is_empty())
        .ok_or("tools must be a nonempty array")?;
    let tools = names
        .iter()
        .map(|name| {
            name.as_str()
                .filter(|name| valid_name(name) && *name != "_server")
                .map(str::to_owned)
                .ok_or("Invalid shared mock tool name")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mock = Mock::parse(&fields, body, directory.join("fixtures"))?;
    if !matches!(mock.kind, Kind::Agent { .. }) {
        return Err("_server.md requires type: agent".into());
    }
    if tools.iter().collect::<BTreeSet<_>>().len() != tools.len() {
        return Err("_server.md lists a tool more than once".into());
    }
    if !mock.expect.is_empty() && tools.len() != 1 {
        return Err("_server.md can use expect only with a single tool".into());
    }
    Ok((tools, mock))
}

impl Mock {
    fn load(text: &str, fixtures: PathBuf) -> Result<Self, String> {
        let (fields, body) = markdown(text)?;
        Self::parse(&fields, body, fixtures)
    }

    fn parse(fields: &Map<String, Value>, body: &str, fixtures: PathBuf) -> Result<Self, String> {
        for key in fields.keys() {
            if !matches!(key.as_str(), "type" | "expect" | "error" | "abort_when") {
                return Err(format!("Unsupported mock field {key:?}"));
            }
        }
        let kind = match fields
            .get("type")
            .map(|value| value.as_str().ok_or("type must be a string"))
            .transpose()?
        {
            None | Some("fixed") => {
                if fields.contains_key("abort_when") {
                    return Err("abort_when requires type: agent".into());
                }
                let error = fields
                    .get("error")
                    .map(|value| value.as_bool().ok_or("error must be boolean"))
                    .transpose()?
                    .unwrap_or(false);
                Kind::Fixed { error }
            }
            Some("agent") => {
                if fields.contains_key("error") {
                    return Err("error requires type: fixed".into());
                }
                let abort_when = fields
                    .get("abort_when")
                    .map(|value| {
                        value
                            .as_str()
                            .filter(|text| !text.trim().is_empty())
                            .map(str::to_owned)
                            .ok_or("abort_when must be a nonempty string")
                    })
                    .transpose()?;
                Kind::Agent { abort_when }
            }
            Some(kind) => return Err(format!("Unknown mock type {kind:?}")),
        };
        let expect = fields
            .get("expect")
            .map(|value| value.as_object().cloned().ok_or("expect must be a mapping"))
            .transpose()?
            .unwrap_or_default();
        for (path, expected) in &expect {
            if path.split('.').any(str::is_empty) {
                return Err("expect keys must be nonempty dotted input paths".into());
            }
            parse_pattern(expected)?;
        }
        Ok(Self {
            body: body.to_owned(),
            fixtures,
            expect,
            kind,
        })
    }

    fn answer(&self, input: &Value) -> Result<String, String> {
        for (field, expected) in &self.expect {
            if get(input, field).is_none_or(|value| !matches_value(value, expected)) {
                return Err(format!("Input field {field:?} did not match expect"));
            }
        }
        let mut rendered = String::new();
        let mut rest = self.body.as_str();
        while let Some((text, after)) = rest.split_once("{{") {
            let (token, tail) = split_template(after).ok_or("Unclosed mock template")?;
            rendered.push_str(text);
            if let Some(field) = token.strip_prefix("input.") {
                rendered.push_str(&input_text(input, field)?);
            } else if let Some(path) = token.strip_prefix("file:fixtures/") {
                rendered.push_str(&self.fixture(&expand_fixture_path(input, path)?)?);
            } else {
                rendered.push_str("{{");
                rendered.push_str(token);
                rendered.push_str("}}");
            }
            if rendered.len() > MAX_TEXT {
                return Err("Mock response exceeds 2 MiB".into());
            }
            rest = tail;
        }
        rendered.push_str(rest);
        if rendered.len() > MAX_TEXT {
            return Err("Mock response exceeds 2 MiB".into());
        }
        Ok(rendered)
    }

    fn fixture(&self, path: &str) -> Result<String, String> {
        let path = Path::new(path);
        if path.as_os_str().is_empty()
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err("Mock fixture paths must stay inside fixtures/".into());
        }
        let parent = path.parent().expect("relative fixture parent");
        let root = super::subdirectory(
            self.fixtures.parent().expect("mock directory"),
            Path::new("fixtures"),
            false,
        )?;
        let directory = super::subdirectory(&root, parent, false)?;
        optional_text(
            &root,
            &directory.join(path.file_name().expect("relative fixture name")),
        )?
        .ok_or_else(|| format!("Missing mock fixture {}", path.display()))
    }
}

fn split_template(text: &str) -> Option<(&str, &str)> {
    let mut nested_input = false;
    for (index, ch) in text.char_indices() {
        match ch {
            '{' if text[index..].starts_with("{input.") => nested_input = true,
            '}' if nested_input => nested_input = false,
            '}' if text[index..].starts_with("}}") => {
                return Some((&text[..index], &text[index + 2..]));
            }
            _ => {}
        }
    }
    None
}

fn get<'a>(input: &'a Value, field: &str) -> Option<&'a Value> {
    field.split('.').try_fold(input, |value, key| match value {
        Value::Array(values) => key
            .parse::<usize>()
            .ok()
            .and_then(|index| values.get(index)),
        _ => value.get(key),
    })
}

fn input_text(input: &Value, field: &str) -> Result<String, String> {
    let value = get(input, field).ok_or_else(|| format!("Missing mock input field {field:?}"))?;
    Ok(value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned))
}

fn expand_fixture_path(input: &Value, path: &str) -> Result<String, String> {
    let mut path = path;
    let mut expanded = String::new();
    while let Some((literal, rest)) = path.split_once("{input.") {
        let (field, next) = rest
            .split_once('}')
            .ok_or("Unclosed fixture path substitution")?;
        expanded.push_str(literal);
        expanded.push_str(&input_text(input, field)?);
        path = next;
    }
    expanded.push_str(path);
    Ok(expanded)
}

fn parse_pattern(value: &Value) -> Result<Option<OutputPattern>, String> {
    let Some((pattern, flags)) = value
        .as_str()
        .and_then(|value| value.strip_prefix('/'))
        .and_then(|value| value.rsplit_once('/'))
        .filter(|(_, flags)| flags.bytes().all(|byte| byte.is_ascii_alphabetic()))
    else {
        return Ok(None);
    };
    let invalid = || format!("Unsupported mock expect pattern /{pattern}/{flags}");
    if !matches!(flags, "" | "i" | "s" | "is" | "si") || pattern.is_empty() {
        return Err(invalid());
    }
    let mut class = false;
    let mut characters = pattern.char_indices().peekable();
    while let Some((index, ch)) = characters.next() {
        match ch {
            '\\' => match characters.next() {
                Some((_, escaped)) if r"\dDsSwWnrtfv.^$[]{}+*?()|/-".contains(escaped) => {}
                _ => return Err(invalid()),
            },
            ']' if class => class = false,
            _ if class => {}
            '[' => class = true,
            '(' | ')' | '|' => return Err(invalid()),
            '^' if index != 0 => return Err(invalid()),
            '$' if characters.peek().is_some() => return Err(invalid()),
            _ => {}
        }
    }
    OutputPattern::new(&format!("(?{flags}:{pattern})"))
        .map(Some)
        .map_err(|_| invalid())
}

fn matches_value(input: &Value, expected: &Value) -> bool {
    if let Ok(Some(pattern)) = parse_pattern(expected) {
        return input
            .as_str()
            .is_some_and(|text| text.len() <= 16 * 1024 && pattern.matches(text).next().is_some());
    }
    match expected {
        Value::Array(values) => values.iter().any(|value| value == input),
        Value::String(kind) => match kind.as_str() {
            "string" => input.is_string(),
            "number" => input.is_number(),
            "boolean" => input.is_boolean(),
            "array" => input.is_array(),
            "object" => input.is_object(),
            _ => expected == input,
        },
        _ => expected == input,
    }
}

#[derive(Args)]
pub(super) struct WorkerArguments {
    alias: String,
    definition: PathBuf,
}

impl WorkerArguments {
    pub async fn run(self) -> Result<(), String> {
        if !valid_name(&self.alias) || self.alias.contains("__") {
            return Err("Invalid mock server alias".into());
        }
        let directory = self
            .definition
            .parent()
            .ok_or("Missing mock control directory")?;
        let server = Server::from_file(&self.definition)?;
        let worker = Worker {
            alias: &self.alias,
            directory,
            server,
        };
        crate::mcp::run_tool_server(
            || worker.server.inventory(),
            |params| worker.invoke(params),
            false,
        )
        .await
    }
}

struct Worker<'a> {
    alias: &'a str,
    directory: &'a Path,
    server: Server,
}

impl Worker<'_> {
    async fn invoke(&self, params: Value) -> Result<Value, (i32, &'static str)> {
        let name = params["name"]
            .as_str()
            .ok_or((-32602, "Expected a mock tool name"))?;
        let mock = self
            .server
            .tools
            .get(name)
            .ok_or((-32602, "Unknown mock tool"))?;
        let input = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let answer = match mock.answer(&input) {
            Ok(output) => output,
            Err(reason) => {
                self.abort(name, reason)
                    .map_err(|_| (-32603, "Cannot record the mock abort"))?;
                return std::future::pending().await;
            }
        };
        let reply = match mock.kind {
            Kind::Fixed { error } => agent::Answer::Output {
                output: answer,
                error,
            },
            Kind::Agent { .. } => agent::request(self.directory, self.alias, name, answer, &input)
                .await
                .map_err(|_| (-32603, "Cannot process the agent mock call"))?,
        };
        let (output, error) = match reply {
            agent::Answer::Output { output, error } => (output, error),
            agent::Answer::Abort(reason) => {
                self.abort(name, reason)
                    .map_err(|_| (-32603, "Cannot record the mock abort"))?;
                return std::future::pending().await;
            }
        };
        let record =
            json!({"server":self.alias,"tool":name,"input":input,"output":output,"error":error});
        self.record(record)
            .map_err(|_| (-32603, "Cannot record the mock call"))?;
        Ok(json!({"content":[{"type":"text","text":output}],"isError":error}))
    }

    fn record(&self, record: Value) -> std::io::Result<()> {
        let calls = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(self.directory.join(CALLS))?;
        let mut row = serde_json::to_vec(&record)?;
        row.push(b'\n');
        FileLock::exclusive(calls)?.write_all(&row)
    }

    fn abort(&self, name: &str, reason: String) -> std::io::Result<()> {
        Abort {
            server: self.alias.to_owned(),
            tool: name.to_owned(),
            reason,
        }
        .publish(self.directory)
    }
}

fn io_error(error: impl std::fmt::Display) -> String {
    format!("MCP mock I/O: {error}")
}

fn required_text(value: &Value, key: &str, path: &Path) -> Result<String, String> {
    value[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("Expected mock field {key:?} in {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_file_templates_reject_paths_above_the_fixtures_directory() {
        let directory = noa_code_tools::tempdir().unwrap();
        let fixtures = directory.path().join("fixtures");
        fs::create_dir(&fixtures).unwrap();
        fs::write(directory.path().join("private.txt"), "outside fixture").unwrap();
        let mock = Mock::load("{{file:fixtures/{input.path}}}", fixtures).unwrap();
        assert_eq!(
            mock.answer(&json!({"path":"../private.txt"})).unwrap_err(),
            "Mock fixture paths must stay inside fixtures/"
        );
    }

    #[cfg(unix)]
    #[test]
    fn mock_file_templates_reject_symlinked_fixture_directories() {
        let directory = noa_code_tools::tempdir().unwrap();
        let fixtures = directory.path().join("fixtures");
        fs::create_dir(&fixtures).unwrap();
        fs::write(directory.path().join("private.txt"), "outside fixture").unwrap();
        std::os::unix::fs::symlink(directory.path(), fixtures.join("linked")).unwrap();
        let mock = Mock::load("{{file:fixtures/linked/private.txt}}", fixtures).unwrap();
        let error = mock.answer(&json!({})).unwrap_err();
        assert!(error.contains("Expected a real directory"), "{error}");
    }

    #[test]
    fn mock_expect_regex_rejects_groups_alternations_and_unknown_flags() {
        for regex in ["/^(foo|bar)$/", "/abc/m", r"/(red)\1/"] {
            let definition = format!("---\nexpect:\n  name: '{regex}'\n---\nmock");
            let result = Mock::load(&definition, PathBuf::new());
            assert_eq!(
                result.err().unwrap(),
                format!("Unsupported mock expect pattern {regex}")
            );
        }
    }
}
