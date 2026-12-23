use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use noa_code_agent::InstructionSources;
use noa_code_core::{Tool, ToolContext, ToolSpec};
use noa_code_tools::{
    Approval, ContextFiles, PermissionMode, PermissionRules, ProtectedPaths, ReadState,
};
use serde_json::{Value, json};

use crate::background_tasks::Tasks;
use crate::mcp::search;
use crate::scheduled_tasks::{Scheduler, WAKEUP_TOOL};
use crate::settings::{
    LaunchMode, Settings,
    managed::{Customization, PluginPolicy},
};
use crate::web_tools::WebClient;
use crate::worktree::{hooks, session::SessionCheckout};

use super::agent;
use super::skill;

mod invoke;
mod runtime;
mod worktree;

use worktree::worktree_spec;

pub(super) struct Workspace {
    origin: Mutex<Arc<Runtime>>,
    active: Mutex<Option<Arc<Active>>>,
    setup: ToolSetup,
}

struct Runtime {
    context: ToolContext,
    tools: BTreeMap<String, Box<dyn Tool>>,
    read_state: ReadState,
    rules: Arc<PermissionRules>,
}

struct Active {
    runtime: Runtime,
    checkout: SessionCheckout,
}

struct ToolSetup {
    settings: Arc<Settings>,
    client: WebClient,
    tasks: Tasks,
    jobs: Arc<Mutex<BTreeMap<String, PathBuf>>>,
    schedules: Option<Scheduler>,
    skills: Option<WorkspaceSkills>,
    mode: PermissionMode,
    protected: ProtectedPaths,
    restricted: bool,
    tool_search: bool,
}

struct WorkspaceSkills {
    files: ContextFiles,
    agents: Arc<crate::agent_profiles::Catalog>,
    trusted: bool,
}

const ENTER_WORKTREE: &str = "EnterWorktree";
const EXIT_WORKTREE: &str = "ExitWorktree";
pub(super) const APPROVE: Approval = |_| false;
const CRON_TOOLS: &[&str] = &["CronCreate", "CronDelete", "CronList"];

impl Workspace {
    pub(super) fn load(cwd: PathBuf, mode: LaunchMode, managed_dir: &Path) -> Result<Self, String> {
        let restricted = mode.restricted;
        let workspace_tools_allowed = !restricted && !mode.bare && !mode.safe;
        let config = crate::claude_config_dir();
        let policy = PluginPolicy::read(managed_dir)
            .map_err(|error| format!("Cannot read managed settings: {error}"))?;
        let mut settings = Settings::load_for_launch(
            &cwd,
            config.as_deref(),
            InstructionSources::ALL,
            None,
            policy,
            mode,
        )?;
        let (mode, _) = settings.configure_permissions(&cwd, None, None, None, &[])?;
        if settings
            .directories
            .worktree_hooks(hooks::Event::Create)
            .next()
            .is_some()
        {
            settings
                .directories
                .start_session(None, None, false, true)
                .map_err(|error| format!("Cannot initialize the worktree hook session: {error}"))?;
        }
        let profile = crate::profile::Profile::detect(&cwd).map_err(|error| error.to_string())?;
        let protected = profile
            .as_ref()
            .map_or_else(ProtectedPaths::default, |profile| profile.protected.clone());
        let rules = &settings.permissions;
        let tool_search = !restricted
            && rules.permits_tool(search::NAME)
            && !matches!(
                settings.model_environment("ENABLE_TOOL_SEARCH").as_deref(),
                Some("false" | "0")
            )
            && !matches!(
                settings
                    .model_environment("CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS")
                    .as_deref(),
                Some("1" | "true")
            );
        let schedules = workspace_tools_allowed.then(|| {
            let scheduler = Scheduler::default();
            scheduler.configure(settings.schedules_enabled(), false, false, Vec::new());
            let root = crate::settings::repository_worktree(&cwd).unwrap_or(&cwd);
            scheduler.configure_project(
                root,
                &cwd,
                mode,
                settings.permissions.clone(),
                protected.clone(),
            );
            scheduler
        });
        let skills = workspace_tools_allowed
            .then(|| workspace_skills(&cwd, config.as_deref(), &settings, profile.as_ref()));
        let setup = ToolSetup {
            client: WebClient::standalone(settings.clone()),
            settings: Arc::new(settings),
            tasks: Tasks::default(),
            jobs: Arc::default(),
            schedules,
            skills,
            mode,
            protected,
            restricted,
            tool_search,
        };
        let origin = setup.runtime(cwd, None)?;
        Ok(Self {
            origin: Mutex::new(Arc::new(origin)),
            setup,
            active: Mutex::new(None),
        })
    }

    pub(super) async fn shutdown(&self) {
        self.setup.tasks.exit_and_wait().await;
    }

    fn active(&self) -> Option<Arc<Active>> {
        self.active.lock().expect("MCP worktree state").clone()
    }

    fn set_active(&self, active: Option<Active>) {
        *self.active.lock().expect("MCP worktree state") = active.map(Arc::new);
    }

    fn origin(&self) -> Arc<Runtime> {
        self.origin.lock().expect("MCP original workspace").clone()
    }

    pub(super) fn list(&self) -> Vec<Value> {
        let active = self.active();
        let origin = self.origin();
        self.specs(
            active
                .as_ref()
                .map_or(origin.as_ref(), |active| &active.runtime),
        )
        .map(|spec| {
            let mut item = json!({
                "name":spec.name,
                "description":spec.description,
                "inputSchema":spec.input_schema,
            });
            if deferred(&spec.name) {
                item["shouldDefer"] = json!(true);
            }
            if spec.name == skill::NAME {
                item["searchHint"] = json!("invoke a slash-command skill");
            }
            if spec.name == agent::NAME {
                item["searchHint"] = json!("delegate work to a subagent");
                item["aliases"] = json!(["Task"]);
            }
            if spec.name == agent::LIST {
                item["searchHint"] = json!("list agents you can SendMessage to");
                item["aliases"] = json!(["ListPeers"]);
                item["backgrounding"] = json!("never");
                item["maxResultSizeChars"] = json!(10000);
            }
            if spec.name == agent::MESSAGE {
                item["searchHint"] = json!("send a message to a subagent");
                item["backgrounding"] = json!("self");
                item["maxResultSizeChars"] = json!(100000);
                item["alwaysLoad"] = json!(false);
            }
            if spec.name == WAKEUP_TOOL {
                item["searchHint"] =
                    json!("schedule the next self-paced loop check or stop the loop");
                item["backgrounding"] = json!("never");
                item["maxResultSizeChars"] = json!(1000);
                item["shouldDefer"] = json!(false);
            }
            item
        })
        .collect()
    }

    fn specs<'a>(&'a self, runtime: &'a Runtime) -> impl Iterator<Item = ToolSpec> + 'a {
        runtime
            .specs()
            .chain(self.setup.tool_search.then(tool_search_spec))
            .chain(
                [ENTER_WORKTREE, EXIT_WORKTREE]
                    .into_iter()
                    .filter(|name| self.setup.worktree_available(name))
                    .map(worktree_spec),
            )
    }
}

fn workspace_skills(
    cwd: &Path,
    config: Option<&Path>,
    settings: &Settings,
    profile: Option<&crate::profile::Profile>,
) -> WorkspaceSkills {
    let sources = InstructionSources::ALL;
    let trusted = crate::settings::workspace_trusted(cwd, config);
    let local_directory = profile.map_or("skills", |profile| profile.skills_dir.as_str());
    let files = ContextFiles::with_permission_rules(
        cwd,
        &[],
        Some(local_directory),
        config,
        settings.permissions.clone(),
    );
    let plugins = crate::plugins::Catalog::discover(
        cwd,
        config,
        sources,
        &[],
        settings,
        &settings.permissions,
        trusted,
    );
    let local_agents = !settings.managed_plugins.locks(Customization::Agents);
    let agents = crate::agent_profiles::Catalog::new(
        cwd.to_owned(),
        config.map(Path::to_path_buf).filter(|_| local_agents),
        local_agents && trusted,
        Default::default(),
        !crate::agent_profiles::builtins_disabled(true),
        true,
        settings.permissions.clone(),
    )
    .with_workspace_hook_trust(crate::mcp::global_config(config).as_deref())
    .with_plugins(&plugins.active);
    files.replace_plugins(
        plugins.active.into(),
        settings
            .managed_plugins
            .adopted_skill_sources(sources, trusted),
        settings.managed_plugins.locks(Customization::Skills),
    );
    WorkspaceSkills {
        files,
        agents: Arc::new(agents),
        trusted,
    }
}

fn tool_search_spec() -> ToolSpec {
    ToolSpec {
        name: search::NAME.into(),
        description:
            "Find deferred tools by keyword or use select: with comma-separated exact tool names."
                .into(),
        input_schema: json!({
            "type":"object",
            "properties":{"query":{"type":"string"},"max_results":{"type":"number","default":5}},
            "required":["query"],
        }),
    }
}

fn deferred(name: &str) -> bool {
    CRON_TOOLS.contains(&name)
        || matches!(
            name,
            "NotebookEdit"
                | "Monitor"
                | "TaskStop"
                | "WebSearch"
                | "WebFetch"
                | agent::MESSAGE
                | ENTER_WORKTREE
                | EXIT_WORKTREE
        )
}
