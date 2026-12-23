use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use noa_code_agent::SessionAgent;
use noa_code_tools::memory::MemoryDirectory;
use noa_code_tools::{
    AgentDefinition, AgentMemoryScope, AgentSource, LocalPlugin, PermissionRules, agent_files,
    directory_agent_files, plugin_agent_files,
};
use serde_json::{Map, Value};

use crate::tool_selection::Selection;
use crate::{settings, tui};

use super::selection::{find, session_agent};

pub(crate) type Definitions = BTreeMap<String, AgentDefinition>;

pub(crate) struct Catalog {
    cwd: PathBuf,
    personal: Option<PathBuf>,
    project: bool,
    explicit: Definitions,
    builtins: bool,
    disable_explore_plan: bool,
    live: bool,
    trusted_hook_roots: BTreeSet<PathBuf>,
    workspace_trust_file: Option<PathBuf>,
    rules: Arc<PermissionRules>,
    cache: Mutex<CatalogCache>,
}

#[derive(Default)]
struct CatalogCache {
    plugin_profiles: Definitions,
    profiles: Option<Arc<Definitions>>,
    added: BTreeMap<PathBuf, Definitions>,
}

impl Catalog {
    pub(crate) fn new(
        cwd: PathBuf,
        personal: Option<PathBuf>,
        project: bool,
        explicit: Definitions,
        builtins: bool,
        live: bool,
        rules: Arc<PermissionRules>,
    ) -> Self {
        Self {
            cwd,
            personal,
            project,
            explicit,
            builtins,
            disable_explore_plan: false,
            live,
            trusted_hook_roots: BTreeSet::new(),
            workspace_trust_file: None,
            rules,
            cache: Mutex::default(),
        }
    }

    pub(crate) fn with_explore_plan_disabled(mut self, disabled: bool) -> Self {
        self.disable_explore_plan = disabled;
        self
    }

    pub(crate) fn with_plugins(mut self, plugins: &[LocalPlugin]) -> Self {
        self.cache
            .get_mut()
            .expect("agent definitions")
            .plugin_profiles = plugin_agent_files(&self.cwd, plugins, &self.rules);
        self
    }

    pub(crate) fn with_workspace_hook_trust(mut self, config: Option<&Path>) -> Self {
        self.workspace_trust_file = config.map(Path::to_owned);
        if self.project {
            self.trusted_hook_roots = settings::workspace_trust_roots(config);
        }
        self
    }

    pub(crate) fn permits_hooks(&self, definition: &AgentDefinition) -> bool {
        definition.source != AgentSource::Workspace
            || definition
                .workspace_hook_root
                .as_ref()
                .is_some_and(|root| self.trusted_hook_roots.contains(root))
    }

    pub(crate) fn profile_memory(
        &self,
        cwd: &Path,
        name: &str,
        definition: &AgentDefinition,
    ) -> Option<MemoryDirectory> {
        let mut components = Path::new(name).components();
        if !matches!(components.next(), Some(std::path::Component::Normal(part)) if part == name)
            || components.next().is_some()
        {
            return None;
        }
        let scope = definition.memory?;
        let (base, folder) = match scope {
            AgentMemoryScope::User if self.permits_hooks(definition) => (
                self.personal.clone().or_else(crate::claude_config_dir)?,
                "agent-memory",
            ),
            AgentMemoryScope::User => return None,
            AgentMemoryScope::Project => (cwd.to_owned(), ".claude/agent-memory"),
            AgentMemoryScope::Local => (cwd.to_owned(), ".claude/agent-memory-local"),
        };
        let base = std::path::absolute(base).ok()?;
        let path = base.join(folder).join(name);
        let memory =
            settings::memory::writable_directory(&path, scope != AgentMemoryScope::User).ok()?;
        if !memory.is_bound_to(&base) || !self.rules.permits_context_file(&path) {
            return None;
        }
        if let Err(error) = memory.prepare() {
            eprintln!(
                "Cannot prepare agent memory for {}: {}",
                tui::safe_text(name),
                tui::safe_text(&error.to_string())
            );
            return None;
        }
        Some(memory)
    }

    pub(super) fn trusts_workspace_root(&self, root: &Path) -> bool {
        self.workspace_trust_file
            .as_deref()
            .and_then(|path| settings::read_file(path, None).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|value| {
                root.to_str()
                    .is_some_and(|root| value["projects"][root]["hasTrustDialogAccepted"] == true)
            })
    }

    pub(crate) fn mcp_servers<'a>(
        &self,
        definition: &'a AgentDefinition,
    ) -> crate::mcp::ProfileServers<'a> {
        crate::mcp::ProfileServers {
            entries: &definition.mcp_servers,
            trusted: definition.source != AgentSource::Workspace
                || definition
                    .mcp_workspace_root
                    .as_deref()
                    .is_some_and(|root| self.trusts_workspace_root(root)),
            explicit: definition.source == AgentSource::Inline,
            workspace: definition.mcp_workspace_root.as_deref(),
        }
    }

    pub(crate) fn has_profile_hooks(&self, added_directories: &[PathBuf]) -> bool {
        self.refresh(added_directories)
            .values()
            .any(|definition| !definition.hooks.is_empty() && self.permits_hooks(definition))
    }

    pub(super) fn profile_hooks(&self, definition: &AgentDefinition) -> Map<String, Value> {
        if self.permits_hooks(definition) {
            definition.hooks.clone()
        } else {
            Map::new()
        }
    }

    pub(super) fn resumed_profile_hooks(
        &self,
        name: &str,
        added_directories: &[PathBuf],
    ) -> Map<String, Value> {
        let definitions = self.refresh(added_directories);
        find(&definitions, name)
            .map_or_else(Map::new, |(_, definition)| self.profile_hooks(definition))
    }

    pub(crate) fn replace_plugins(&self, plugins: &[LocalPlugin]) -> Arc<Definitions> {
        let plugin_profiles = plugin_agent_files(&self.cwd, plugins, &self.rules);
        let mut cache = self.cache.lock().expect("agent definitions");
        cache.plugin_profiles = plugin_profiles;
        let mut profiles = cache
            .profiles
            .as_deref()
            .expect("loaded agent definitions")
            .clone();
        profiles.retain(|_, agent| agent.source != AgentSource::Plugin);
        cache.add_plugins(&mut profiles);
        let profiles = Arc::new(profiles);
        cache.profiles = Some(profiles.clone());
        profiles
    }

    pub(crate) fn refresh(&self, added_directories: &[PathBuf]) -> Arc<Definitions> {
        let mut cache = self.cache.lock().expect("agent definitions");
        if !self.live
            && let Some(profiles) = &cache.profiles
        {
            return profiles.clone();
        }
        self.reload(&mut cache, added_directories)
    }

    fn reload(&self, cache: &mut CatalogCache, added_directories: &[PathBuf]) -> Arc<Definitions> {
        let mut profiles = agent_files(&self.cwd, None, self.project, &[], &self.rules);
        if self.project {
            for directory in added_directories {
                let definitions = cache
                    .added
                    .entry(directory.clone())
                    .or_insert_with(|| directory_agent_files(directory, &self.rules));
                for (name, definition) in definitions {
                    profiles
                        .entry(name.clone())
                        .or_insert_with(|| definition.clone());
                }
            }
        }
        for (name, definition) in
            agent_files(&self.cwd, self.personal.as_deref(), false, &[], &self.rules)
        {
            profiles.entry(name).or_insert(definition);
        }
        cache.add_plugins(&mut profiles);
        profiles.extend(self.explicit.clone());
        if self.builtins {
            for name in AgentDefinition::BUILTINS {
                if self.disable_explore_plan && matches!(name, "Explore" | "Plan") {
                    continue;
                }
                profiles.entry(name.into()).or_insert_with(|| {
                    AgentDefinition::builtin(name).expect("known built-in agent")
                });
            }
        }
        let profiles = Arc::new(profiles);
        cache.profiles = Some(profiles.clone());
        profiles
    }

    pub(super) fn known(&self) -> Arc<Definitions> {
        self.cache
            .lock()
            .expect("agent definitions")
            .profiles
            .as_ref()
            .expect("loaded agent definitions")
            .clone()
    }

    pub(crate) fn sdk_agents(&self) -> Vec<Value> {
        self.known()
            .iter()
            .map(|(name, agent)| {
                let mut entry = serde_json::json!({"name":name,"description":agent.description});
                if let Some(model) = &agent.model {
                    entry["model"] = serde_json::json!(model);
                }
                entry
            })
            .collect()
    }

    pub(crate) fn sdk_main_agent(
        &self,
        name: &str,
    ) -> Result<(SessionAgent, AgentDefinition), String> {
        let definitions = self.known();
        let (name, definition) = find(&definitions, name)
            .ok_or_else(|| format!("Agent {:?} not found", tui::safe_text(name)))?;
        let agent = session_agent(name, definition);
        Selection::defaults().restrict(&agent)?;
        let mut definition = definition.clone();
        if !self.permits_hooks(&definition) {
            definition.hooks.clear();
        }
        Ok((agent, definition))
    }
}

impl CatalogCache {
    fn add_plugins(&self, profiles: &mut Definitions) {
        for (name, definition) in &self.plugin_profiles {
            profiles
                .entry(name.clone())
                .or_insert_with(|| definition.clone());
        }
    }
}
