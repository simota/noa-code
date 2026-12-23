use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use noa_code_agent::{FileInstructionLookup, SharedTool};
use noa_code_core::{Tool, ToolOutput};
use noa_code_tools::{
    FileChangeFeedback, PermissionMode, PermissionRules, ProtectedPaths, SkillShellRuntime, Verify,
    WorktreePaths,
};

use crate::managed_sessions::random_session_id;
use crate::{lsp, settings, shell_mode, worktree};

use super::super::forks::is_parent_only_fork_tool;
use super::Delegator;

pub(in crate::agent_profiles) struct ActiveWorktree {
    pub(in crate::agent_profiles) checkout: worktree::SubagentCheckout,
    pub(in crate::agent_profiles) language: lsp::WorktreeLease,
}

impl Delegator {
    pub(in crate::agent_profiles) async fn acquire_worktree(
        &self,
        recorded: &mut worktree::RecordedCheckout,
    ) -> Result<ActiveWorktree, ToolOutput> {
        if self.settings.permissions.sandbox_mode(self.permissions) == PermissionMode::ReadOnly {
            return Err(ToolOutput::error(
                "Cannot resume an isolated subagent in read-only mode.",
            ));
        }
        if !self
            .settings
            .permissions
            .permits_context_file(&recorded.root)
        {
            return Err(ToolOutput::error(
                "Cannot resume subagent worktree: its directory is denied by the active settings.",
            ));
        }
        let mut binding = recorded.clone();
        let cwd = self.cwd.clone();
        let failure = |error: &dyn std::fmt::Display| {
            ToolOutput::error(format!("Cannot resume subagent worktree: {error}"))
        };
        let (updated, lease) = tokio::task::spawn_blocking(move || {
            let lease = binding.acquire(&cwd)?;
            Ok::<_, io::Error>((binding, lease))
        })
        .await
        .map_err(|error| failure(&error))?
        .map_err(|error| failure(&error))?;
        *recorded = updated;
        Ok(self.activate_worktree(lease))
    }

    fn activate_worktree(&self, checkout: worktree::SubagentCheckout) -> ActiveWorktree {
        let language = self.language_servers.lease_worktree(checkout.path());
        ActiveWorktree { checkout, language }
    }

    pub(in crate::agent_profiles) fn instructions_for(
        &self,
        worktree: Option<&WorktreePaths>,
    ) -> Option<Arc<FileInstructionLookup>> {
        self.file_instructions.as_ref().map(|lookup| {
            let Some(paths) = worktree else {
                return lookup.clone();
            };
            let paths = paths.clone();
            let lookup = lookup.clone();
            Arc::new(move |path: &Path| match paths.in_origin(path) {
                Some(origin) => lookup(&origin),
                None => lookup(path),
            }) as Arc<FileInstructionLookup>
        })
    }

    pub(in crate::agent_profiles) async fn create_worktree(
        &self,
        cwd: PathBuf,
        parent: Option<&WorktreePaths>,
    ) -> Result<(WorktreePaths, ActiveWorktree), ToolOutput> {
        let use_head = self.settings.worktree_uses_head();
        let rules = self.settings.permissions.clone();
        let original = parent.map(|paths| paths.origin.clone());
        let failure = |error: &dyn std::fmt::Display| {
            ToolOutput::error(format!("Cannot create subagent worktree: {error}"))
        };
        let directories = &self.settings.directories;
        if directories
            .worktree_hooks(worktree::hooks::Event::Create)
            .next()
            .is_some()
        {
            directories
                .ensure_hook_session()
                .map_err(|error| failure(&error))?;
            let id = random_session_id().map_err(|error| failure(&error))?;
            let origin = original.unwrap_or_else(|| {
                settings::repository_worktree(&cwd)
                    .unwrap_or(&cwd)
                    .to_owned()
            });
            let root =
                worktree::hooks::create_path(&cwd, &format!("agent-{id}"), directories, &rules)
                    .await
                    .map_err(|error| failure(&error))?;
            let checkout = worktree::SubagentCheckout::hook(&origin, root.clone())
                .map_err(|error| failure(&error))?;
            return Ok((
                WorktreePaths { origin, root },
                self.activate_worktree(checkout),
            ));
        }
        let (repository, origin) = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
            let repository = worktree::Repository::open(&cwd)?;
            if let Some(origin) = &original
                && !repository.same_repository(&worktree::Repository::open(origin)?)
            {
                return Err(io::Error::other(
                    "the parent subagent's worktree repository changed",
                ));
            }
            let origin = original.unwrap_or_else(|| repository.checkout.clone());
            Ok((repository, origin))
        })
        .await
        .map_err(|error| failure(&error))?
        .map_err(|error| failure(&error))?;
        let base = repository
            .base_commit(use_head)
            .await
            .map_err(|error| failure(&error))?;
        let (paths, checkout) = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
            let temporary = repository.temporary(&base, |relative, source, destination| {
                rules.permits_context_file(source)
                    && rules.permits_context_file(destination)
                    && rules.permits_context_file(&origin.join(relative))
            })?;
            let paths = WorktreePaths {
                origin,
                root: temporary.path.clone(),
            };
            Ok((paths, temporary))
        })
        .await
        .map_err(|error| failure(&error))?
        .map_err(|error| failure(&error))?;
        Ok((
            paths,
            self.activate_worktree(worktree::SubagentCheckout::Git(checkout)),
        ))
    }

    pub(in crate::agent_profiles) fn worktree_tools(
        &self,
        inherited: Vec<SharedTool>,
        paths: &WorktreePaths,
        keep_fork_controls: bool,
    ) -> Vec<SharedTool> {
        let (rules, protected) = self.shell_policy(Some(paths));
        let language = inherited
            .iter()
            .any(|tool| tool.spec().name == lsp::NAME)
            .then(|| {
                lsp::LanguageTool::for_worktree(
                    self.language_servers.clone(),
                    rules.clone(),
                    &paths.root,
                )
            });
        let feedback = language
            .clone()
            .map(|tool| Arc::new(tool) as Arc<dyn FileChangeFeedback>);
        let (mut tools, bash) = noa_code_tools::session_tools_with_file_feedback(
            self.permissions,
            self.approve,
            protected.clone(),
            rules.clone(),
            None,
            feedback,
        );
        if let Some(language) = language {
            tools.push(Box::new(language));
        }
        let bash = bash
            .with_git_instructions(self.settings.git_instructions_enabled())
            .with_git_attribution(self.settings.git_attribution_instructions());
        if let Some(tool) = tools.iter_mut().find(|tool| tool.spec().name == "bash") {
            *tool = if let Some((key, limits)) = &self.shell_background {
                Box::new(shell_mode::AgentBash {
                    bash: bash.clone(),
                    tasks: self.background.clone(),
                    key: key.clone(),
                    limits: *limits,
                    isolated_process: false,
                })
            } else {
                Box::new(bash.clone())
            };
        }
        if let Some(max_ms) = self.monitor_timeout_ms {
            tools.push(Box::new(shell_mode::Monitor {
                bash,
                tasks: self.background.clone(),
                max_ms,
                proxy: shell_mode::ProxySettings::from_environment(|key| {
                    self.settings.monitor_network_environment(key)
                }),
                policy: self.settings.managed_plugins.clone(),
            }));
        }
        tools.push(self.background.stop_tool(rules.clone(), self.approve));
        if let Some(plan) = &self.verification {
            tools.push(Box::new(
                Verify::new(plan.clone(), self.permissions, self.approve, protected)
                    .with_permission_rules(rules),
            ));
        }
        let mut bound: BTreeMap<_, _> = tools
            .into_iter()
            .map(|tool| (tool.spec().name, SharedTool::from(tool)))
            .collect();
        inherited
            .into_iter()
            .filter_map(|tool| {
                let name = tool.spec().name;
                if matches!(name.as_str(), "project_context" | "Skill")
                    || keep_fork_controls && is_parent_only_fork_tool(&name)
                {
                    Some(tool)
                } else {
                    bound.remove(&name)
                }
            })
            .collect()
    }

    fn shell_policy(
        &self,
        worktree: Option<&WorktreePaths>,
    ) -> (Arc<PermissionRules>, ProtectedPaths) {
        match worktree {
            Some(paths) => (
                Arc::new(
                    self.settings
                        .permissions
                        .for_subagent_worktree(paths.clone()),
                ),
                self.protected.in_worktree(paths),
            ),
            None => (self.settings.permissions.clone(), self.protected.clone()),
        }
    }

    pub(in crate::agent_profiles) fn skill_shell(
        &self,
        worktree: Option<&WorktreePaths>,
    ) -> SkillShellRuntime {
        let (rules, protected) = self.shell_policy(worktree);
        SkillShellRuntime {
            bash: Some(
                noa_code_tools::Bash::new(self.permissions, self.approve, protected)
                    .with_permission_rules(rules),
            ),
            disabled: self.settings.directories.skill_shell_disabled(),
            ..SkillShellRuntime::default()
        }
    }
}
