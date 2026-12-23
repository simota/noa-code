use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use noa_code_agent::{Session, SessionConfig, SessionJournal, SessionResume};
use noa_code_tools::{AgentDefinition, AgentSource, ReadState};
use serde_json::{Value, json};

use crate::managed_sessions::{parse_session_id, random_session_id, state_directory};
use crate::worktree::RecordedCheckout;

const METADATA_LIMIT: u64 = 64 * 1024;

pub(super) struct SavedAgent {
    pub id: String,
    pub name: Option<String>,
    pub teammate: bool,
    pub ancestors: Vec<String>,
    pub max_turns: usize,
    pub auto_compact_window: Option<u32>,
    pub explicit_effort: Option<String>,
    pub policy: u64,
    pub worktree: Option<RecordedCheckout>,
    pub mcp: Option<McpProfile>,
    pub revival: Option<SavedRevival>,
    pub fork_description: Option<String>,
    pub parent_tool_use_id: Option<String>,
    pub description: Option<String>,
    pub user_stopped: bool,
}

pub(super) struct SavedRevival {
    pub description: String,
    pub explicit_profile: bool,
    pub source: AgentSource,
    pub workspace_root: Option<PathBuf>,
}

impl SavedRevival {
    fn encode(&self) -> Value {
        let source = match self.source {
            AgentSource::Inline => "inline",
            AgentSource::User => "user",
            AgentSource::Workspace => "workspace",
            AgentSource::Plugin => "plugin",
            AgentSource::Builtin => "builtin",
        };
        json!({
            "description":self.description,
            "explicit_profile":self.explicit_profile,
            "source":source,
            "workspace_root":self.workspace_root.as_ref().map(|root| root.as_os_str().as_bytes()),
        })
    }

    fn decode(value: &Value) -> io::Result<Self> {
        let source = match value["source"].as_str() {
            Some("inline") => AgentSource::Inline,
            Some("user") => AgentSource::User,
            Some("workspace") => AgentSource::Workspace,
            Some("plugin") => AgentSource::Plugin,
            Some("builtin") => AgentSource::Builtin,
            _ => return Err(io::Error::other("invalid saved teammate profile source")),
        };
        let workspace_root: Option<Vec<u8>> =
            serde_json::from_value(value["workspace_root"].clone())?;
        let workspace_root = workspace_root.map(|root| PathBuf::from(OsString::from_vec(root)));
        if workspace_root
            .as_ref()
            .is_some_and(|root| !root.is_absolute())
        {
            return Err(io::Error::other("invalid saved teammate workspace root"));
        }
        Ok(Self {
            description: serde_json::from_value(value["description"].clone())?,
            explicit_profile: serde_json::from_value(value["explicit_profile"].clone())?,
            source,
            workspace_root,
        })
    }
}

#[derive(Clone)]
pub(super) struct McpProfile {
    origin: McpOrigin,
    pub servers: BTreeSet<String>,
    pub tools: BTreeSet<String>,
}

#[derive(Clone, PartialEq, Eq)]
enum McpOrigin {
    Inline,
    User,
    Workspace(PathBuf),
}

impl McpProfile {
    pub fn new(
        definition: &AgentDefinition,
        servers: BTreeSet<String>,
        tools: BTreeSet<String>,
    ) -> Option<Self> {
        if servers.is_empty() || tools.is_empty() {
            return None;
        }
        Some(Self {
            origin: McpOrigin::of(definition)?,
            servers,
            tools,
        })
    }

    pub fn matches(&self, definition: &AgentDefinition) -> bool {
        McpOrigin::of(definition).as_ref() == Some(&self.origin)
    }

    fn encode(&self) -> io::Result<Value> {
        let origin = match &self.origin {
            McpOrigin::Inline => json!("inline"),
            McpOrigin::User => json!("user"),
            McpOrigin::Workspace(path) => json!({"workspace": serde_json::to_value(path)?}),
        };
        Ok(json!({"origin":origin,"servers":self.servers,"tools":self.tools}))
    }

    fn decode(value: &Value) -> io::Result<Self> {
        let origin = match value["origin"].as_str() {
            Some("inline") => McpOrigin::Inline,
            Some("user") => McpOrigin::User,
            None => {
                let root: PathBuf = serde_json::from_value(value["origin"]["workspace"].clone())?;
                if !root.is_absolute() {
                    return Err(io::Error::other("invalid subagent MCP workspace"));
                }
                McpOrigin::Workspace(root)
            }
            _ => return Err(io::Error::other("invalid subagent MCP origin")),
        };
        let servers: BTreeSet<String> = serde_json::from_value(value["servers"].clone())?;
        if servers.is_empty()
            || !servers
                .iter()
                .all(|name| noa_code_tools::mcp::valid_name(name) && !name.contains("__"))
        {
            return Err(io::Error::other("invalid saved subagent MCP servers"));
        }
        let tools: BTreeSet<String> = serde_json::from_value(value["tools"].clone())?;
        if tools.is_empty()
            || !tools.iter().all(|name| {
                name.starts_with("mcp__")
                    || matches!(
                        name.as_str(),
                        noa_code_tools::mcp::LIST_RESOURCES | noa_code_tools::mcp::READ_RESOURCE
                    )
            })
        {
            return Err(io::Error::other("invalid saved subagent MCP tools"));
        }
        Ok(Self {
            origin,
            servers,
            tools,
        })
    }
}

impl McpOrigin {
    fn of(definition: &AgentDefinition) -> Option<Self> {
        match definition.source {
            AgentSource::Inline => Some(Self::Inline),
            AgentSource::User => Some(Self::User),
            AgentSource::Workspace => Some(Self::Workspace(definition.mcp_workspace_root.clone()?)),
            AgentSource::Builtin | AgentSource::Plugin => None,
        }
    }
}

#[derive(Clone)]
pub(super) struct Store {
    base: PathBuf,
    root: PathBuf,
}

impl Store {
    pub fn for_journal(journal: &SessionJournal) -> io::Result<Option<Self>> {
        let Some(key) = journal.storage_identity()? else {
            return Ok(None);
        };
        let base = state_directory()?.join("subagents");
        Ok(Some(Self::new(base, &key)))
    }

    pub fn new(base: PathBuf, key: &str) -> Self {
        Self {
            root: base.join(key),
            base,
        }
    }

    fn ensure_directory(&self) -> io::Result<()> {
        let state = self.base.parent().expect("state directory");
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(state)?;
        for dir in [&self.base, &self.root] {
            match DirBuilder::new().mode(0o700).create(dir) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            private_dir(dir)?;
        }
        Ok(())
    }

    pub fn transcript(&self, id: &str) -> PathBuf {
        self.root.join(format!("agent-{id}.jsonl"))
    }

    pub(super) fn create_fork(
        &self,
        id: &str,
        config: SessionConfig,
    ) -> io::Result<SessionJournal> {
        self.ensure_directory()?;
        Session::create(&self.transcript(id), config).map(Session::into_journal)
    }

    pub fn create(&self, agent: &SavedAgent, config: SessionConfig) -> io::Result<SessionJournal> {
        self.ensure_directory()?;
        let session = Session::create(&self.transcript(&agent.id), config)?;
        self.update(agent)?;
        Ok(session.into_journal())
    }

    pub fn update(&self, agent: &SavedAgent) -> io::Result<()> {
        let worktree = agent
            .worktree
            .as_ref()
            .map(RecordedCheckout::encode)
            .transpose()?;
        let mut metadata = json!({
            "version": 1,
            "name": agent.name,
            "ancestors": agent.ancestors,
            "max_turns": agent.max_turns,
            "auto_compact_window": agent.auto_compact_window,
            "explicit_effort": agent.explicit_effort,
            "policy": agent.policy,
            "worktree": worktree
        });
        if agent.teammate {
            metadata["teammate"] = json!(true);
        }
        if let Some(mcp) = &agent.mcp {
            metadata["mcp_profile"] = mcp.encode()?;
        }
        if let Some(revival) = &agent.revival {
            metadata["revival"] = revival.encode();
        }
        if let Some(description) = &agent.fork_description {
            metadata["fork_description"] = json!(description);
        }
        if let Some(id) = &agent.parent_tool_use_id {
            metadata["parent_tool_use_id"] = json!(id);
        }
        if let Some(description) = &agent.description {
            metadata["description"] = json!(description);
        }
        if agent.user_stopped {
            metadata["user_stopped"] = json!(true);
        }
        self.write_private(&self.meta_path(&agent.id), |file| {
            serde_json::to_writer(&mut *file, &metadata)?;
            file.write_all(b"\n")
        })
    }

    pub fn load_read_state(&self, id: &str) -> io::Result<ReadState> {
        private_dir(&self.base)?;
        private_dir(&self.root)?;
        let path = self.read_state_path(id);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(ReadState::default());
            }
            Err(error) => return Err(error),
        };
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("expected private subagent read history"));
        }
        ReadState::from_snapshot(BufReader::new(File::open(path)?))
    }

    pub fn save_read_state(&self, id: &str, state: &ReadState) -> io::Result<()> {
        if state.is_empty() {
            return Ok(());
        }
        self.write_private(&self.read_state_path(id), |file| {
            let mut writer = BufWriter::new(file);
            state.write_snapshot(&mut writer)?;
            writer.flush()
        })
    }

    fn write_private(
        &self,
        path: &Path,
        write: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        private_dir(&self.base)?;
        private_dir(&self.root)?;
        let temporary = self
            .root
            .join(format!("agent-{}.tmp", random_session_id()?));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        let result = (|| {
            write(&mut file)?;
            file.sync_data()?;
            fs::rename(&temporary, path)?;
            File::open(&self.root)?.sync_all()
        })();
        if result.is_err() && temporary.exists() {
            fs::remove_file(&temporary)?;
        }
        result
    }

    pub fn matching(&self, to: &str, ancestors: &[String]) -> io::Result<Vec<SavedAgent>> {
        if !self.is_available()? {
            return Ok(Vec::new());
        }
        if let Ok(id) = parse_session_id(to) {
            return match self.read_meta(id) {
                Ok(agent) if !agent.teammate && agent.ancestors.starts_with(ancestors) => {
                    Ok(vec![agent])
                }
                Ok(_) => Ok(Vec::new()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(error) => Err(error),
            };
        }
        let mut agents = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let Some(id) = metadata_id(&entry) else {
                continue;
            };
            let agent = self.read_meta(id)?;
            if !agent.teammate
                && agent.name.as_deref() == Some(to)
                && agent.ancestors.starts_with(ancestors)
            {
                agents.push(agent);
                if agents.len() == 2 {
                    break;
                }
            }
        }
        Ok(agents)
    }

    pub(super) fn saved_subagents(&self) -> io::Result<Vec<SavedAgent>> {
        if !self.is_available()? {
            return Ok(Vec::new());
        }
        let mut forks = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let Some(id) = metadata_id(&entry?) else {
                continue;
            };
            let agent = self.read_meta(id)?;
            if !agent.teammate {
                forks.push(agent);
            }
        }
        Ok(forks)
    }

    fn is_available(&self) -> io::Result<bool> {
        match private_dir(&self.base).and_then(|()| private_dir(&self.root)) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(super) fn saved_subagent(&self, id: &str) -> io::Result<SavedAgent> {
        private_dir(&self.base)?;
        private_dir(&self.root)?;
        let fork = self.read_meta(parse_session_id(id).map_err(io::Error::other)?)?;
        if fork.teammate {
            return Err(io::Error::other("saved task is a teammate"));
        }
        Ok(fork)
    }

    pub fn reopen_teammate(&self, id: &str) -> io::Result<(SavedAgent, SessionResume)> {
        let agent = self.teammate(id)?;
        let session = SessionResume::open(&self.transcript(&agent.id))?;
        Ok((agent, session))
    }

    pub fn teammate(&self, id: &str) -> io::Result<SavedAgent> {
        private_dir(&self.base)?;
        private_dir(&self.root)?;
        let id = parse_session_id(id).map_err(io::Error::other)?;
        let agent = self.read_meta(id)?;
        if !agent.teammate || !agent.ancestors.is_empty() {
            return Err(io::Error::other(
                "saved agent is not an in-process teammate",
            ));
        }
        Ok(agent)
    }

    fn meta_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("agent-{id}.json"))
    }

    fn read_state_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("agent-{id}.reads.json"))
    }

    fn read_meta(&self, id: String) -> io::Result<SavedAgent> {
        let path = self.meta_path(&id);
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::other("expected private subagent metadata"));
        }
        let mut bytes = Vec::new();
        File::open(path)?
            .take(METADATA_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > METADATA_LIMIT {
            return Err(io::Error::other("subagent metadata is too large"));
        }
        let value: Value = serde_json::from_slice(&bytes)?;
        if value["version"] != 1 {
            return Err(io::Error::other("unsupported saved subagent metadata"));
        }
        let ancestors: Vec<String> = serde_json::from_value(value["ancestors"].clone())?;
        if ancestors
            .iter()
            .any(|id| parse_session_id(id).as_ref() != Ok(id))
        {
            return Err(io::Error::other("invalid saved subagent ancestry"));
        }
        Ok(SavedAgent {
            id,
            name: serde_json::from_value(value["name"].clone())?,
            teammate: value
                .get("teammate")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or(false),
            ancestors,
            max_turns: value["max_turns"]
                .as_u64()
                .and_then(|count| usize::try_from(count).ok())
                .filter(|count| *count > 0)
                .ok_or_else(|| io::Error::other("invalid saved subagent turn limit"))?,
            explicit_effort: serde_json::from_value(value["explicit_effort"].clone())?,
            auto_compact_window: serde_json::from_value(value["auto_compact_window"].clone())?,
            policy: value["policy"]
                .as_u64()
                .ok_or_else(|| io::Error::other("invalid saved subagent permission policy"))?,
            worktree: value
                .get("worktree")
                .filter(|value| !value.is_null())
                .map(RecordedCheckout::decode)
                .transpose()?,
            mcp: value
                .get("mcp_profile")
                .map(McpProfile::decode)
                .transpose()?,
            revival: value.get("revival").map(SavedRevival::decode).transpose()?,
            fork_description: value
                .get("fork_description")
                .map(|value| serde_json::from_value(value.clone()))
                .transpose()?,
            parent_tool_use_id: serde_json::from_value(value["parent_tool_use_id"].clone())?,
            description: value
                .get("description")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?,
            user_stopped: value
                .get("user_stopped")
                .or_else(|| value.get("fork_user_stopped"))
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or(false),
        })
    }
}

fn metadata_id(entry: &fs::DirEntry) -> Option<String> {
    let name = entry.file_name();
    parse_session_id(
        name.to_str()?
            .strip_prefix("agent-")?
            .strip_suffix(".json")?,
    )
    .ok()
}

fn private_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
        return Err(io::Error::other("expected a private subagent directory"));
    }
    Ok(())
}
