use std::sync::atomic::{AtomicBool, Ordering};

use noa_code_tools::{
    PermissionDestination, PermissionOperation, PermissionRuleSource, RuleBehavior,
};

use super::*;

pub(crate) struct ModelSkills {
    connections: Connections,
    bypass_available: bool,
}

async fn approval_origin(server: &str, definition: &Definition, cwd: &Path) -> io::Result<String> {
    let endpoint = match definition.connection_endpoint() {
        Some(ConnectionEndpoint::Remote(origin, path, query)) => json!([origin, path, query]),
        Some(ConnectionEndpoint::Stdio(argv)) => {
            json!([argv, cwd.as_os_str().as_encoded_bytes()])
        }
        None => {
            return Err(io::Error::other(
                "Cannot resolve the MCP skill's server identity",
            ));
        }
    };
    let workspace = matches!(definition.source, "project" | "local" | "flag")
        .then(|| cwd.as_os_str().as_encoded_bytes());
    let identity = json!([
        server,
        definition.source,
        workspace,
        endpoint,
        definition.value
    ]);
    mcp::sha256(identity.to_string().as_bytes()).await
}

async fn version_rule(prefix: &str, identity: &Value) -> io::Result<String> {
    let version = mcp::sha256(identity.to_string().as_bytes()).await?;
    Ok(format!("{prefix}{version}"))
}

struct ApprovalFile<'a> {
    files: &'a crate::settings::PermissionFiles,
    rules: &'a PermissionRules,
    cwd: &'a Path,
}

impl<'a> ApprovalFile<'a> {
    fn new(policy: &'a ConnectionPolicy, cwd: &'a Path) -> Option<Self> {
        Some(Self {
            files: policy.skill_approval_files.as_ref()?,
            rules: &policy.rules,
            cwd,
        })
    }

    fn versions(&self) -> Vec<String> {
        let Some(path) = self.files.personal_rules_path() else {
            return Vec::new();
        };
        self.rules.listed_permission_rules().into_iter().filter_map(|rule| {
            if rule.behavior != RuleBehavior::Allow || !matches!(rule.source, PermissionRuleSource::Settings(source) if source == path) {
                return None;
            }
            Some(rule.text.strip_prefix("Skill(")?.strip_suffix(')')?.to_owned())
        }).collect()
    }

    fn remove<'b>(&self, stale: impl IntoIterator<Item = &'b String>) -> Result<(), String> {
        let stale: Vec<_> = stale
            .into_iter()
            .map(|rule| json!({"toolName":"Skill","ruleContent":rule}))
            .collect();
        if stale.is_empty() {
            return Ok(());
        }
        self.save(json!({"type":"removeRules","behavior":"allow","rules":stale}))
    }

    fn save(&self, update: Value) -> Result<(), String> {
        let operation: PermissionOperation =
            serde_json::from_value(update).expect("valid MCP skill rule update");
        self.files.apply(
            self.rules,
            self.cwd,
            PermissionDestination::UserSettings,
            &[&operation],
        )
    }
}

pub(super) fn observe_approvals(
    policy: &ConnectionPolicy,
    server: &str,
    definition: &Arc<Definition>,
    cwd: &Path,
) -> Option<mcp::SkillPublicationObserver> {
    let files = policy.skill_approval_files.clone()?;
    let rules = policy.rules.clone();
    let pending = policy.skill_revocations.clone();
    let server = server.to_owned();
    let definition = definition.clone();
    let cwd = cwd.to_owned();
    Some(Box::new(move |publication| {
        let (files, rules, pending, server, definition, cwd) = (
            files.clone(),
            rules.clone(),
            pending.clone(),
            server.clone(),
            definition.clone(),
            cwd.clone(),
        );
        Box::pin(async move {
            let file = ApprovalFile {
                files: &files,
                rules: &rules,
                cwd: &cwd,
            };
            let approvals = file.versions();
            let mut stale = BTreeSet::new();
            let mut origin = None;
            for skill in publication {
                let base = format!("{server}:{}@sha256:", skill.name);
                if !approvals.iter().any(|rule| rule.starts_with(&base)) {
                    continue;
                }
                if origin.is_none() {
                    origin = Some(approval_origin(&server, &definition, &cwd).await?);
                }
                let prefix = format!("{base}{}:", origin.as_deref().expect("MCP approval origin"));
                let current = match skill.identity {
                    Some(identity) => Some(version_rule(&prefix, &identity).await?),
                    None => None,
                };
                stale.extend(
                    approvals
                        .iter()
                        .filter(|rule| {
                            rule.starts_with(&prefix) && Some(rule.as_str()) != current.as_deref()
                        })
                        .cloned(),
                );
            }
            let mut pending = pending.lock().expect("MCP skill revocations");
            pending.extend(stale);
            file.remove(&*pending).map_err(io::Error::other)?;
            pending.clear();
            Ok(())
        })
    }))
}

impl ModelSkills {
    pub(crate) fn new(connections: Connections, bypass_available: bool) -> Self {
        Self {
            connections,
            bypass_available,
        }
    }

    async fn load(
        &self,
        policy: &ConnectionPolicy,
        (server, entry): (&str, &Arc<ServerEntry>),
        skill: &mcp::Skill,
        (name, arguments, input): (&str, &str, &Value),
    ) -> Result<ToolOutput, ToolOutput> {
        if !skill.model_invocable() || !skill.permitted(&policy.rules, name, arguments) {
            return Err(ToolOutput::rejected(
                "MCP skill invocation is disabled by permissions",
            ));
        }
        let file = ApprovalFile::new(policy, &policy.cwd).expect("MCP skill discovery policy");
        let version = async {
            let owner = skill.server_name();
            let origin = approval_origin(owner, &entry.definition, &policy.cwd).await?;
            version_rule(
                &format!("{owner}:{}@sha256:{origin}:", skill.name),
                &skill.approval_identity(),
            )
            .await
        }
        .await
        .map_err(|error| ToolOutput::error(error.to_string()))?;
        let user_settings = file.files.personal_rules_path();
        let remember = Arc::new(AtomicBool::new(false));
        skill
            .authorize(
                &policy.rules,
                mcp::SkillApproval {
                    command: name,
                    arguments,
                    approve: policy.approve,
                    remember: user_settings.map(|_| &remember),
                    policy: mcp::SkillApprovalPolicy {
                        user_settings,
                        allow_all_versions: entry.definition.managed
                            || matches!(entry.definition.source, "user" | "local"),
                        version_rule: &version,
                        mode: policy.mode,
                        bypass_available: self.bypass_available,
                        nested: skill.nested(&self.connections.held_skills),
                    },
                },
                input,
            )
            .await?;
        if !self
            .connections
            .get(server)
            .is_some_and(|current| Arc::ptr_eq(&current, entry))
            || !policy.rules.permits_tool("Skill")
            || !skill.permitted(&policy.rules, name, arguments)
        {
            return Err(ToolOutput::rejected(
                "MCP skill or permissions changed during approval",
            ));
        }
        let body = skill.load_with_grant(&self.connections.held_skills, || {
            if remember.load(Ordering::Relaxed) {
                file.save(json!({"type":"addRules","behavior":"allow","rules":[{"toolName":"Skill","ruleContent":version}]}))
                    .map_err(io::Error::other)?;
            }
            Ok(())
        }).await.map_err(|error| ToolOutput::error(format!("Cannot load MCP skill: {error}")))?;
        Ok(ToolOutput::ok(format!(
            "MCP skill /{name}\n\n{body}\n\nArguments: {arguments}"
        ))
        .with_invoked_skill(name)
        .with_response(json!({"success":true,"commandName":name,"status":"inline"})))
    }
}

#[async_trait]
impl mcp::SkillSource for ModelSkills {
    fn choices(&self) -> Vec<(String, String)> {
        let Some(policy) = &self.connections.policy else {
            return Vec::new();
        };
        self.connections
            .inventory
            .read()
            .expect("MCP servers")
            .entries
            .iter()
            .flat_map(|(server, entry)| {
                entry.skills().into_iter().filter_map(move |skill| {
                    let name = format!("{server}:{}", skill.name);
                    (skill.model_invocable() && skill.permitted(&policy.rules, &name, ""))
                        .then_some((name, skill.description))
                })
            })
            .collect()
    }

    fn supports_uri_lookup(&self) -> bool {
        self.connections.policy.as_ref().is_some_and(|policy| {
            policy.skill_approval_files.is_some()
                && policy.rules.permits_mcp_tool(mcp::READ_RESOURCE)
                && self
                    .connections
                    .inventory
                    .read()
                    .expect("MCP servers")
                    .entries
                    .iter()
                    .any(|(name, entry)| {
                        policy.rules.permits_mcp_tool(&format!("mcp__{name}"))
                            && entry
                                .control
                                .as_ref()
                                .is_some_and(mcp::ConnectionControl::supports_skill_uri)
                    })
        })
    }

    async fn invoke(&self, name: &str, arguments: &str, input: &Value) -> Option<ToolOutput> {
        let policy = self.connections.policy.as_ref()?;
        let (server, alias) = split_server_reference(name)?;
        let entry = self.connections.get(server)?;
        let by_uri = mcp::valid_skill_uri(alias);
        let entry = if by_uri && entry.cached.is_some() {
            self.connections
                .entry_for_use(server, TOOL_CONNECTION_WAIT)
                .await?
        } else {
            entry
        };
        let skill = if by_uri {
            match entry
                .control
                .as_ref()?
                .skill_by_uri(alias, &policy.rules, name, arguments)
                .await
            {
                Ok(skill) => skill,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                    return Some(ToolOutput::rejected(error.to_string()));
                }
                Err(error) => {
                    return Some(ToolOutput::error(format!("Cannot load MCP skill: {error}")));
                }
            }
        } else {
            entry
                .skills()
                .into_iter()
                .find(|skill| skill.name == alias)?
        };
        Some(
            self.load(policy, (server, &entry), &skill, (name, arguments, input))
                .await
                .unwrap_or_else(|output| output),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[derive(Default)]
    struct ReconnectState {
        revision: AtomicUsize,
        notifications: Mutex<Option<mcp::ServerNotifications>>,
        methods: Mutex<Vec<String>>,
    }

    #[derive(Clone)]
    struct SkillConnector {
        state: Arc<ReconnectState>,
        entries: Arc<[Value; 2]>,
    }

    impl mcp::Connector for SkillConnector {
        fn open(&self) -> mcp::IoFuture<'_, Box<dyn mcp::Transport>> {
            let transport = SkillTransport {
                state: self.state.clone(),
                entry: self.entries[self.state.revision.load(Ordering::Relaxed)].clone(),
                request: Value::Null,
            };
            Box::pin(async move { Ok(Box::new(transport) as Box<dyn mcp::Transport>) })
        }

        fn reconnect_mode(&self) -> mcp::ReconnectMode {
            mcp::ReconnectMode::Http
        }

        fn modern_protocol_probe(&self) -> bool {
            true
        }
    }

    struct SkillTransport {
        state: Arc<ReconnectState>,
        entry: Value,
        request: Value,
    }

    impl mcp::Transport for SkillTransport {
        fn send(&mut self, request: Value) -> mcp::IoFuture<'_, ()> {
            self.request = request;
            Box::pin(async { Ok(()) })
        }

        fn receive(&mut self) -> mcp::IoFuture<'_, Value> {
            Box::pin(async {
                let method = self.request["method"].as_str().unwrap();
                self.state.methods.lock().unwrap().push(method.to_owned());
                let result = match method {
                    "server/discover" => {
                        json!({"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"resources":{},"extensions":{"io.modelcontextprotocol/skills":{}}}})
                    }
                    "resources/list" => {
                        json!({"resultType":"complete","resources":[],"cacheScope":"private","ttlMs":0})
                    }
                    "skills/list" => {
                        json!({"resultType":"complete","skills":[self.entry],"cacheScope":"private","ttlMs":0})
                    }
                    method => panic!("unexpected request {method}"),
                };
                Ok(json!({"jsonrpc":"2.0","id":self.request["id"],"result":result}))
            })
        }

        fn set_notifications(&mut self, notifications: mcp::ServerNotifications) {
            *self.state.notifications.lock().unwrap() = Some(notifications);
        }
    }

    #[tokio::test]
    async fn automatic_recovery_revokes_a_published_skill_version_before_exposing_it() {
        let area = noa_code_tools::tempdir().unwrap();
        let cwd = area.path().canonicalize().unwrap();
        let user = cwd.join("personal");
        std::fs::create_dir(&user).unwrap();
        let unrelated = "Skill(other:guide@sha256:untouched)";
        std::fs::write(
            user.join("settings.json"),
            json!({"permissions":{"allow":[unrelated]}}).to_string(),
        )
        .unwrap();
        let settings = Settings::load_with_managed(
            &cwd,
            Some(&user),
            InstructionSources::ALL,
            None,
            &cwd.join("managed"),
        )
        .unwrap();
        let published = |revision: &str| {
            json!({
                "uri":"skill://guide/SKILL.md", "frontmatter":{"name":"guide","description":revision},
                "resources":[{"uri":"skill://guide/SKILL.md","size":1,"digest":format!("sha256:{}", revision.repeat(64))}]
            })
        };
        let state = Arc::new(ReconnectState::default());
        let connector = SkillConnector {
            state: state.clone(),
            entries: Arc::new([published("a"), published("b")]),
        };
        let mut catalog = Catalog::from_explicit(
            ExplicitServers::read(
                &[r#"{"docs":{"type":"http","url":"https://example.invalid/mcp"}}"#.into()],
                false,
            )
            .unwrap(),
        )
        .with_mcp_skills(Some(settings.permission_files.clone()));
        catalog.test_connector = Some(Arc::new(move || Box::new(connector.clone())));
        let connections = catalog
            .connect(
                &cwd,
                &settings.permissions,
                PermissionMode::WorkspaceWrite,
                &Selection::defaults(),
                &ServerSettings::default(),
                (|_| false, |_| false),
            )
            .await;
        let policy = connections.policy.as_ref().unwrap();
        let server = connections.get("docs").unwrap();
        let control = server.control.as_ref().unwrap();
        let old = control.skills().pop().unwrap();
        let origin = approval_origin("docs", &server.definition, &cwd)
            .await
            .unwrap();
        let version = version_rule(
            &format!("docs:guide@sha256:{origin}:"),
            &old.approval_identity(),
        )
        .await
        .unwrap();
        let file = ApprovalFile::new(policy, &cwd).unwrap();
        file.save(json!({"type":"addRules","behavior":"allow","rules":[{"toolName":"Skill","ruleContent":version}]})).unwrap();
        assert_eq!(file.versions().len(), 2);

        for (revision, description) in [(1, "b"), (0, "a")] {
            let mut updates = control.inventory_updates();
            state.revision.store(revision, Ordering::Relaxed);
            state
                .notifications
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .disconnected();
            tokio::time::timeout(
                Duration::from_secs(6),
                updates.wait_for(|_| {
                    control
                        .skills()
                        .first()
                        .is_some_and(|skill| skill.description == description)
                }),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(file.versions(), ["other:guide@sha256:untouched"]);
            let persisted: Value =
                serde_json::from_slice(&std::fs::read(user.join("settings.json")).unwrap())
                    .unwrap();
            assert_eq!(persisted["permissions"]["allow"], json!([unrelated]));
        }

        let rejected = old.load(&connections.held_skills).await.unwrap_err();
        assert!(
            rejected
                .to_string()
                .contains("catalog changed during approval")
        );
        let methods = state.methods.lock().unwrap();
        assert_eq!(
            methods
                .iter()
                .filter(|method| *method == "skills/list")
                .count(),
            3
        );
        assert!(
            !methods
                .iter()
                .any(|method| matches!(method.as_str(), "skills/get" | "resources/read"))
        );
        control.disconnect();
    }
}
