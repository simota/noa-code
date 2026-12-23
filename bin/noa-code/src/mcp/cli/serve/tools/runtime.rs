use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use noa_code_core::{Tool, ToolContext, ToolSpec};
use noa_code_tools::{
    Bash, PermissionRules, ProtectedPaths, ReadState, SkillShellRuntime, WorktreePaths,
};
use serde_json::json;

use crate::mcp::cli::serve::agent::{self, Agent, AgentRuntime, ListAgents, MessageAgent};
use crate::mcp::cli::serve::findings::ReportFindings;
use crate::mcp::cli::serve::skill::{self, Skill};
use crate::print_output::canonical_tool;
use crate::scheduled_tasks::Scheduler;
use crate::shell_mode::{AgentBash, BackgroundKey, Monitor, ProxySettings};
use crate::web_tools;

use super::{APPROVE, Runtime, ToolSetup, WorkspaceSkills};

impl ToolSetup {
    pub(super) fn worktree_available(&self, name: &str) -> bool {
        !self.restricted
            && !self.settings.permissions.blocks_writes_outside_workspace()
            && self.settings.permissions.permits_tool(name)
    }

    pub(super) fn runtime(
        &self,
        cwd: PathBuf,
        paths: Option<WorktreePaths>,
    ) -> Result<Runtime, String> {
        let (rules, protected) = paths.map_or_else(
            || (self.settings.permissions.clone(), self.protected.clone()),
            |paths| {
                let protected = self.protected.in_worktree(&paths);
                let rules = Arc::new(self.settings.permissions.for_subagent_worktree(paths));
                (rules, protected)
            },
        );
        rules
            .check_required_sandbox(&cwd, self.mode, &protected)
            .map_err(|error| format!("Sandbox is required but unavailable: {error}"))?;
        let tasks = &self.tasks;
        let (mut tools, bash) = noa_code_tools::session_tools_with_file_feedback(
            self.mode,
            APPROVE,
            protected.clone(),
            rules.clone(),
            None,
            None,
        );
        tools.retain(|tool| {
            matches!(
                tool.spec().name.as_str(),
                "read" | "write" | "edit" | "NotebookEdit"
            )
        });
        if let Some(skills) = &self.skills {
            tools.extend(self.agent_tools(skills, &rules, protected, &bash));
        }
        if !self.restricted && bash.available() {
            tools.push(Box::new(AgentBash {
                bash: bash.clone(),
                key: BackgroundKey::default(),
                tasks: tasks.clone(),
                limits: None,
                isolated_process: false,
            }));
            tools.push(Box::new(Monitor {
                bash,
                tasks: tasks.clone(),
                max_ms: 1_800_000,
                proxy: ProxySettings::from_environment(|key| {
                    self.settings.monitor_network_environment(key)
                }),
                policy: self.settings.managed_plugins.clone(),
            }));
            tools.push(tasks.stop_tool(rules.clone(), APPROVE));
        }
        if !self.restricted {
            if rules.permits_tool(ReportFindings::NAME) {
                tools.push(Box::new(ReportFindings::new(rules.clone(), APPROVE)));
            }
            let search_limit = self.settings.web_search_limit(true);
            let fetch_enabled = self.settings.web_fetch_enabled();
            tools.extend(
                web_tools::TOOLS
                    .into_iter()
                    .filter(|kind| *kind != noa_code_tools::WebTool::Fetch || fetch_enabled)
                    .map(|kind| {
                        Box::new(web_tools::Web {
                            kind,
                            client: self.client.clone(),
                            rules: rules.clone(),
                            approve: APPROVE,
                            search_limit: search_limit.clone(),
                            background: tasks.clone(),
                        }) as Box<dyn Tool>
                    }),
            );
        }
        let tools: BTreeMap<_, _> = tools
            .into_iter()
            .filter(|tool| tool.available() && rules.permits_tool(&tool.spec().name))
            .chain(
                self.schedules
                    .iter()
                    .flat_map(Scheduler::mcp_tools)
                    .filter(|tool| rules.permits_tool(&tool.spec().name)),
            )
            .map(|tool| (canonical_tool(&tool.spec().name).to_owned(), tool))
            .collect();
        let read_state = ReadState::default();
        read_state.set_read_tool_available(tools.contains_key("Read"));
        Ok(Runtime {
            context: ToolContext { cwd },
            tools,
            read_state,
            rules,
        })
    }

    fn agent_tools(
        &self,
        skills: &WorkspaceSkills,
        rules: &Arc<PermissionRules>,
        protected: ProtectedPaths,
        bash: &Bash,
    ) -> Vec<Box<dyn Tool>> {
        let mut tools: Vec<Box<dyn Tool>> = Vec::new();
        let trusted = skills.trusted;
        let mut settings = self.settings.as_ref().clone();
        settings.permissions = rules.clone();
        settings.trusted_workspace_gateway = trusted;
        let runtime = Arc::new(AgentRuntime {
            catalog: skills.agents.clone(),
            files: skills.files.clone(),
            directories: Arc::new(settings.directories.clone()),
            settings,
            mode: self.mode,
            protected,
            tasks: self.tasks.clone(),
            trusted,
            followups: Default::default(),
            jobs: self.jobs.clone(),
        });
        if rules.permits_tool(skill::NAME) {
            tools.push(Box::new(Skill {
                files: runtime.bind_forks(),
                settings: self.settings.clone(),
                shell: SkillShellRuntime {
                    bash: trusted.then(|| bash.clone()),
                    disabled: self.settings.directories.skill_shell_disabled(),
                    ..SkillShellRuntime::default()
                },
                trusted,
            }));
        }
        if rules.permits_tool(agent::NAME) {
            tools.push(Box::new(Agent(runtime.clone())));
        }
        if rules.permits_tool(agent::LIST) {
            tools.push(Box::new(ListAgents(runtime.clone())));
        }
        if rules.permits_tool(agent::MESSAGE) {
            tools.push(Box::new(MessageAgent(runtime)));
        }
        tools
    }
}

impl Runtime {
    pub(super) fn specs(&self) -> impl Iterator<Item = ToolSpec> + '_ {
        self.tools
            .iter()
            .filter(|(_, tool)| tool.available())
            .map(|(name, tool)| {
                let spec = tool.spec();
                let mut schema = spec.input_schema;
                for &(wire, local) in aliases(name) {
                    let properties = schema["properties"]
                        .as_object_mut()
                        .expect("workspace tool properties");
                    let property = properties.remove(local).expect("workspace tool property");
                    properties.insert(wire.into(), property);
                    if let Some(required) = schema["required"].as_array_mut() {
                        for key in required.iter_mut().filter(|key| **key == local) {
                            *key = json!(wire);
                        }
                    }
                }
                if name == "Bash" {
                    schema["properties"]["description"] = json!({"type":"string"});
                    schema["properties"]
                        .as_object_mut()
                        .expect("Bash properties")
                        .remove("timeout_secs");
                }
                ToolSpec {
                    name: name.clone(),
                    description: spec.description,
                    input_schema: schema,
                }
            })
    }
}

pub(super) fn aliases(name: &str) -> &'static [(&'static str, &'static str)] {
    match name {
        "Read" | "Write" => &[("file_path", "path")],
        "Edit" => &[
            ("file_path", "path"),
            ("old_string", "old"),
            ("new_string", "new"),
        ],
        _ => &[],
    }
}
