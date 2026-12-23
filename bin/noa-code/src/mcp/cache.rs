use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use noa_code_core::ToolSpec;
use noa_code_core::file_lock::FileLock;
use noa_code_tools::mcp;
use serde_json::{Value, json};

use super::{Definition, http};
use crate::settings::Settings;
use crate::wall_clock::unix_millis;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_STALE_SECS: u64 = 7 * 24 * 60 * 60;

pub(super) struct Store {
    root: PathBuf,
    profile: Option<PathBuf>,
    ttl_secs: u64,
    max_stale_secs: u64,
    strikes: u64,
}

pub(super) struct Hit {
    pub seen_ms: u64,
    pub age_secs: u64,
    pub refresh: bool,
    pub tools: Vec<ToolDefinition>,
}

pub(super) struct ToolDefinition {
    pub spec: ToolSpec,
    pub status: Value,
    pub always_load: Option<bool>,
}

impl ToolDefinition {
    pub fn visible_to(&self, audience: &str) -> bool {
        (audience != "model" || noa_code_core::mcp_tool_name_fits_model(&self.spec.name))
            && self.status["_meta"]["ui"]["visibility"]
                .as_array()
                .is_none_or(|items| items.iter().any(|item| item == audience))
    }
}

impl Store {
    pub fn configured(settings: &Settings, profile: Option<&Path>) -> Option<Self> {
        if settings.model_environment("MCP_DISCOVERY_CACHE").as_deref() != Some("1") {
            return None;
        }
        let number = |key: &str, default| {
            settings
                .model_environment(key)
                .and_then(|value| value.parse::<u64>().ok())
                .unwrap_or(default)
        };
        let max_stale_secs = number("MCP_DISCOVERY_CACHE_MAX_STALE_S", 14_400).min(MAX_STALE_SECS);
        Some(Self {
            root: crate::managed_sessions::state_directory()
                .ok()?
                .join("mcp-discovery-v1"),
            profile: profile.map(Path::to_owned),
            ttl_secs: number("MCP_DISCOVERY_CACHE_TTL_S", 900).min(max_stale_secs),
            max_stale_secs,
            strikes: number("MCP_DISCOVERY_CACHE_STRIKES", 1).max(1),
        })
    }

    pub fn key(&self, cwd: &Path, name: &str, definition: &Definition) -> Option<String> {
        let value = &definition.value;
        if value.get("headersHelper").is_some() {
            return None;
        }
        let transport = super::remote_kind(value).ok()??;
        let kind = match transport {
            super::RemoteKind::Http(http::Kind::Http) => "http",
            super::RemoteKind::Http(http::Kind::Sse) => "sse",
            super::RemoteKind::WebSocket => return None,
        };
        let url = definition.expand(value["url"].as_str()?, true).ok()?;
        let url = transport.endpoint(&url).ok()?;
        if value.get("oauth").is_some()
            || super::oauth::Entry::configured(self.profile.as_deref(), name, definition, &url)
                .is_some_and(|entry| entry.has_oauth_state())
        {
            return None;
        }
        let mut digest = DefaultHasher::new();
        (
            &self.profile,
            cwd,
            name,
            definition.source,
            kind,
            url.as_str(),
        )
            .hash(&mut digest);
        if kind == "http" && mcp::probe_modern_protocol() {
            (mcp::MODERN_PROTOCOL, "x-mcp-header").hash(&mut digest);
        }
        if let Some(headers) = value.get("headers") {
            for (name, value) in headers.as_object()? {
                transport.header_name(name).ok()?;
                let value = definition.expand(value.as_str()?, true).ok()?;
                reqwest::header::HeaderValue::from_str(&value).ok()?;
                (name, value).hash(&mut digest);
            }
        }
        Some(format!("{:016x}", digest.finish()))
    }

    pub fn get(&self, key: &str, server: &str) -> Option<Hit> {
        let value = self.read(key)?;
        let seen_ms = value["seen"].as_u64()?;
        let age_secs = unix_millis()?.checked_sub(seen_ms)? / 1000;
        if age_secs > self.max_stale_secs || value["failures"].as_u64()? >= self.strikes {
            return None;
        }
        let prefix = mcp::qualified_name(server, "");
        let mut names = BTreeSet::new();
        let mut tools = Vec::new();
        for value in value["tools"].as_array()? {
            let status = value["status"].clone();
            let name = status["name"].as_str()?;
            let remote = name
                .strip_prefix(&prefix)
                .filter(|tool| mcp::valid_name(tool))?;
            let schema = &value["inputSchema"];
            if !names.insert(name.to_owned()) {
                return None;
            }
            let Ok(spec) = mcp::model_tool_spec(
                name.to_owned(),
                status["description"].as_str().unwrap_or(remote),
                schema,
            ) else {
                continue;
            };
            tools.push(ToolDefinition {
                spec,
                status,
                always_load: value["alwaysLoad"].as_bool(),
            });
        }
        Some(Hit {
            seen_ms,
            age_secs,
            refresh: age_secs > self.ttl_secs,
            tools,
        })
    }

    pub fn save(&self, key: &str, tools: Vec<Value>) -> io::Result<()> {
        let seen_ms =
            unix_millis().ok_or_else(|| io::Error::other("invalid discovery cache clock"))?;
        let _lock = self.lock()?;
        self.write(key, &json!({"seen":seen_ms,"failures":0,"tools":tools}))
    }

    pub fn refresh_failed(&self, key: &str, seen_ms: u64) -> io::Result<()> {
        let _lock = self.lock()?;
        if let Some(mut value) = self.read(key)
            && value["seen"].as_u64() == Some(seen_ms)
            && let Some(failures) = value["failures"].as_u64()
        {
            value["failures"] = json!(failures.saturating_add(1));
            self.write(key, &value)?;
        }
        Ok(())
    }

    pub fn clear(&self, key: &str) -> io::Result<()> {
        let _lock = self.lock()?;
        match fs::remove_file(self.root.join(key)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn lock(&self) -> io::Result<FileLock> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.root.join(".lock"))?;
        Ok(FileLock::try_exclusive(lock)?)
    }

    fn read(&self, key: &str) -> Option<Value> {
        let path = self.root.join(key);
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        (bytes.len() <= MAX_BYTES)
            .then(|| serde_json::from_slice(&bytes).ok())
            .flatten()
    }

    fn write(&self, key: &str, value: &Value) -> io::Result<()> {
        let contents = value.to_string();
        if contents.len() > MAX_BYTES {
            return Err(io::Error::other("MCP discovery cache entry is too large"));
        }
        let temp = self.root.join(format!(
            ".{}.tmp",
            crate::managed_sessions::random_session_id()?
        ));
        let result = crate::sessions::write_private(&temp, &contents)
            .and_then(|()| fs::rename(&temp, self.root.join(key)));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    use noa_code_core::ToolContext;
    use noa_code_tools::{PermissionMode, PermissionRules};

    use super::*;
    use crate::mcp::{Catalog, Connections, Selection, ServerSettings};

    struct Fixture {
        opens: Arc<AtomicUsize>,
        calls: Arc<AtomicUsize>,
        schema: Value,
        fail_open: Option<usize>,
    }

    impl mcp::Connector for Fixture {
        fn open(&self) -> mcp::IoFuture<'_, Box<dyn mcp::Transport>> {
            let open = self.opens.fetch_add(1, Ordering::Relaxed);
            let transport = FixtureTransport {
                outgoing: Value::Null,
                schema: self.schema.clone(),
                calls: self.calls.clone(),
            };
            Box::pin(async move {
                if self.fail_open == Some(open) {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        "fixture offline",
                    ));
                }
                Ok(Box::new(transport) as Box<dyn mcp::Transport>)
            })
        }
    }

    struct FixtureTransport {
        outgoing: Value,
        schema: Value,
        calls: Arc<AtomicUsize>,
    }

    impl mcp::Transport for FixtureTransport {
        fn send(&mut self, message: Value) -> mcp::IoFuture<'_, ()> {
            self.outgoing = message;
            Box::pin(async { Ok(()) })
        }

        fn receive(&mut self) -> mcp::IoFuture<'_, Value> {
            Box::pin(async move {
                let result = match self.outgoing["method"].as_str().unwrap() {
                    "initialize" => json!({
                        "protocolVersion":"2025-11-25","serverInfo":{"name":"fixture","version":"1"},
                        "capabilities":{"tools":{}}
                    }),
                    "tools/list" => json!({"tools":[{
                        "name":"lookup","description":"Look up a local fixture","inputSchema":self.schema
                    },{
                        "name":"app","inputSchema":{"type":"object"},"_meta":{"ui":{"visibility":["app"]}}
                    }]}),
                    "tools/call" => {
                        self.calls.fetch_add(1, Ordering::Relaxed);
                        json!({"content":[{"type":"text","text":"fixture result"}]})
                    }
                    other => panic!("unexpected request: {other}"),
                };
                Ok(json!({"jsonrpc":"2.0","id":self.outgoing["id"],"result":result}))
            })
        }
    }

    fn store(cwd: &Path) -> Store {
        Store {
            root: cwd.join("cache"),
            profile: None,
            ttl_secs: 900,
            max_stale_secs: 14_400,
            strikes: 1,
        }
    }

    fn remote(kind: &str, header: &str) -> Definition {
        Definition::new(
            json!({
                "type":kind,"url":"https://fixture.invalid/path?scope=example",
                "headers":{"X-Fixture":header},"alwaysLoad":true
            }),
            "user",
            false,
        )
        .unwrap()
    }

    fn launch(
        cwd: &Path,
        kind: &str,
        (opens, calls): (&Arc<AtomicUsize>, &Arc<AtomicUsize>),
        schema: Value,
        fail_open: Option<usize>,
        permissions: &Arc<PermissionRules>,
    ) -> (Connections, tokio::task::JoinSet<()>) {
        let (opens, calls) = (opens.clone(), calls.clone());
        Catalog {
            definitions: [("fixture".into(), remote(kind, "synthetic-header"))].into(),
            cache: Some(store(cwd)),
            test_connector: Some(Arc::new(move || {
                Box::new(Fixture {
                    opens: opens.clone(),
                    calls: calls.clone(),
                    schema: schema.clone(),
                    fail_open,
                })
            })),
            ..Catalog::default()
        }
        .start(
            cwd,
            permissions,
            PermissionMode::Full,
            &Selection::defaults(),
            &ServerSettings::default(),
            (|_| false, |_| false),
        )
    }

    #[tokio::test]
    async fn remote_cache_advertises_tools_on_launch_and_connects_once_for_first_use() {
        for kind in ["http", "sse"] {
            let workspace = noa_code_tools::tempdir().unwrap();
            let cwd = workspace.path();
            let opens = Arc::new(AtomicUsize::new(0));
            let calls = Arc::new(AtomicUsize::new(0));
            let rules = Arc::default();
            let startup = || {
                launch(
                    cwd,
                    kind,
                    (&opens, &calls),
                    json!({"type":"object"}),
                    None,
                    &rules,
                )
            };
            let (first, tasks) = startup();
            tasks.join_all().await;
            drop(first);
            assert_eq!(opens.load(Ordering::Relaxed), 1);

            let (cached, tasks) = startup();
            assert!(tasks.is_empty());
            assert_eq!(cached.status()["mcpServers"][0]["status"], "cached");
            assert_eq!(
                cached.status()["mcpServers"][0]["tools"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
            let tools = cached.model_tools();
            assert_eq!(
                tools
                    .iter()
                    .map(|tool| tool.spec().name)
                    .collect::<Vec<_>>(),
                ["mcp__fixture__lookup"]
            );
            assert_eq!(opens.load(Ordering::Relaxed), 1);
            let context = ToolContext { cwd: cwd.into() };
            let call = json!({"tool":"mcp__fixture__lookup"});
            let (one, two) =
                tokio::join!(tools[0].run(json!({}), &context), cached.call_tool(&call),);
            assert_eq!(one.content, "fixture result");
            assert_eq!(two.unwrap()["content"][0]["text"], "fixture result");
            assert_eq!(opens.load(Ordering::Relaxed), 2);
            assert_eq!(calls.load(Ordering::Relaxed), 2);
            assert_eq!(cached.status()["mcpServers"][0]["status"], "connected");

            let store = store(cwd);
            let key = store
                .key(cwd, "fixture", &remote(kind, "synthetic-header"))
                .unwrap();
            let path = store.root.join(key);
            let persisted = fs::read_to_string(&path).unwrap();
            assert!(!persisted.contains("synthetic-header"));
            assert!(!persisted.contains("fixture.invalid"));
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
            let other = store
                .key(cwd, "fixture", &remote(kind, "other-header"))
                .unwrap();
            assert!(store.get(&other, "fixture").is_none());

            assert!(
                cached
                    .begin_connection_change(
                        &json!({"subtype":"mcp_toggle","serverName":"fixture","enabled":false}),
                        true,
                    )
                    .unwrap()
                    .is_none()
            );
            assert!(!path.exists());
        }
    }

    #[tokio::test]
    async fn plugin_menu_reports_cached_servers_from_the_selected_installation_without_connecting()
    {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let rules = Arc::default();
        let cache = store(cwd);
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = opens.clone();
        let mut catalog = Catalog {
            test_connector: Some(Arc::new(move || {
                Box::new(Fixture {
                    opens: observed.clone(),
                    calls: Arc::default(),
                    schema: json!({"type":"object"}),
                    fail_open: None,
                })
            })),
            ..Catalog::default()
        };
        for (name, server) in [("alpha", "docs"), ("beta", "other")] {
            let root = cwd.join(name);
            fs::create_dir_all(root.join(".claude-plugin")).unwrap();
            fs::write(
                root.join(".claude-plugin/plugin.json"),
                json!({"name": name, "mcpServers": {(server): remote("http", "synthetic-header").value}})
                    .to_string(),
            ).unwrap();
            let (plugins, errors) =
                noa_code_tools::LocalPlugin::discover(&[root], &rules, |_, _| true);
            assert!(errors.is_empty(), "{errors:?}");
            catalog.add_plugins(&plugins, cwd);
        }
        for (name, definition) in &catalog.definitions {
            let key = cache.key(cwd, name, definition).unwrap();
            cache
                .save(
                    &key,
                    vec![json!({
                        "status": {"name": mcp::qualified_name(name, "lookup")},
                        "inputSchema": {"type":"object"}
                    })],
                )
                .unwrap();
        }
        catalog.cache = Some(cache);
        let (connections, startup) = catalog.start(
            cwd,
            &rules,
            PermissionMode::Full,
            &Selection::defaults(),
            &ServerSettings::default(),
            (|_| false, |_| false),
        );
        assert!(startup.is_empty());
        let menu = connections.plugin_menu_entries(&cwd.join("alpha"));
        let [(key, label)] = menu.as_slice() else {
            panic!("expected the selected plugin's only server: {menu:?}");
        };
        assert_eq!(key, "plugin_alpha_docs");
        assert!(label.starts_with("MCP docs · cached · "), "{label}");
        assert!(label.ends_with("connects on first use · 1 tool"), "{label}");
        assert_eq!(opens.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn cached_model_call_checks_the_live_schema_before_dispatch() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let (opens, calls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let rules = Arc::default();
        let (_, startup) = launch(
            cwd,
            "http",
            (&opens, &calls),
            json!({"type":"object"}),
            None,
            &rules,
        );
        startup.join_all().await;
        let (cached, _) = launch(
            cwd,
            "http",
            (&opens, &calls),
            json!({"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}),
            None,
            &rules,
        );
        let tools = cached.model_tools();
        let output = tools[0]
            .run(json!({}), &ToolContext { cwd: cwd.into() })
            .await;
        assert!(output.is_error);
        assert_eq!(
            output.content,
            "Tool arguments do not match the current MCP schema"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            cached.model_tools()[0].spec().input_schema["required"],
            json!(["query"])
        );
    }

    #[tokio::test]
    async fn cached_union_is_flattened_but_calls_use_the_original_argument_constraints() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let (opens, calls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let rules = Arc::default();
        let schema = json!({"oneOf":[
            {"properties":{"id":{"type":"string"}},"required":["id"]},
            {"properties":{"name":{"type":"string"}},"required":["name"]}
        ]});
        let start = || launch(cwd, "http", (&opens, &calls), schema.clone(), None, &rules);
        let (_, initial) = start();
        initial.join_all().await;
        let (cached, pending) = start();
        assert!(pending.is_empty());
        let tools = cached.model_tools();
        let spec = tools[0].spec();
        assert_eq!(
            spec.input_schema,
            json!({"type":"object","properties":{
                "id":{"type":"string"},"name":{"type":"string"}
            }})
        );
        assert!(
            spec.description
                .starts_with("Use exactly one of these parameter groups")
        );
        let cx = ToolContext { cwd: cwd.into() };
        let rejected = tools[0].run(json!({"id":"1","name":"two"}), &cx).await;
        assert_eq!(
            rejected.content,
            "Tool arguments do not match the current MCP schema"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(cached.model_tools()[0].spec(), spec);
        let output = cached.model_tools()[0].run(json!({"id":"1"}), &cx).await;
        assert_eq!(output.content, "fixture result");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn expired_discovery_connects_at_startup() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let (opens, calls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let rules = Arc::default();
        let schema = json!({"type":"object"});
        let start = || launch(cwd, "http", (&opens, &calls), schema.clone(), None, &rules);
        let (_, tasks) = start();
        tasks.join_all().await;

        let store = store(cwd);
        let key = store
            .key(cwd, "fixture", &remote("http", "synthetic-header"))
            .unwrap();
        let mut data = store.read(&key).unwrap();
        data["seen"] = json!(unix_millis().unwrap() - (store.max_stale_secs + 5) * 1000);
        store.write(&key, &data).unwrap();

        let (servers, tasks) = start();
        assert_eq!(servers.status()["mcpServers"][0]["status"], "pending");
        tasks.join_all().await;
        assert_eq!(opens.load(Ordering::Relaxed), 2);
        assert_eq!(servers.status()["mcpServers"][0]["status"], "connected");
    }

    #[tokio::test]
    async fn failed_background_refresh_counts_a_strike_and_allows_first_use_to_connect() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let cwd = workspace.path();
        let (opens, calls) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let rules = Arc::default();
        let schema = json!({"type":"object"});
        let launch = |fail_open| {
            launch(
                cwd,
                "http",
                (&opens, &calls),
                schema.clone(),
                fail_open,
                &rules,
            )
        };
        let (_, startup) = launch(None);
        startup.join_all().await;
        let store = store(cwd);
        let key = store
            .key(cwd, "fixture", &remote("http", "synthetic-header"))
            .unwrap();
        let mut data = store.read(&key).unwrap();
        data["seen"] = json!(unix_millis().unwrap() - 950_000);
        store.write(&key, &data).unwrap();

        let (cached, startup) = launch(Some(1));
        assert!(startup.is_empty());
        assert_eq!(cached.status()["mcpServers"][0]["status"], "cached");
        cached
            .wait_for_connections(Duration::from_secs(2), |name, _| name == "fixture")
            .await;
        assert!(store.get(&key, "fixture").is_none());
        let response = cached
            .call_tool(&json!({"tool":"mcp__fixture__lookup"}))
            .await
            .unwrap();
        assert_eq!(response["content"][0]["text"], "fixture result");
        assert_eq!(opens.load(Ordering::Relaxed), 3);
        assert!(store.get(&key, "fixture").is_some());
    }

    #[test]
    fn a_released_cache_lock_is_free_while_a_forked_child_still_holds_it() {
        let workspace = noa_code_tools::tempdir().unwrap();
        let store = store(workspace.path());
        let held = store.lock().unwrap();
        let child = crate::forked_child::ForkedChild::holding_descriptors();
        drop(held);
        let relocked = store.lock().map(drop);
        assert!(child.release().unwrap().success());
        relocked.unwrap();
        store
            .save(
                "entry",
                vec![json!({"status":{"name":"mcp__fixture__lookup"}})],
            )
            .unwrap();
        assert_eq!(store.read("entry").unwrap()["failures"], 0);
    }
}
