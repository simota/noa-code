use std::path::Path;
use std::sync::Arc;

use noa_code_core::{ToolDisposition, ToolOutput, ToolSpec};
use noa_code_tools::{PermissionMode, WorktreePaths};
use serde_json::{Map, Value, json};

use crate::worktree::session::SessionCheckout;
use crate::worktree::{Repository, hooks};

use super::{APPROVE, Active, ENTER_WORKTREE, Runtime, Workspace};

impl Workspace {
    pub(super) async fn worktree_call(
        &self,
        tool: &'static str,
        arguments: Map<String, Value>,
        origin: &Runtime,
        active: Option<&Active>,
    ) -> ToolOutput {
        if let Err(error) = self.setup.settings.permissions.authorize_named_tool(
            tool,
            "change the active worktree",
            APPROVE,
        ) {
            return error;
        }
        let result = match WorktreeRequest::parse(tool, &arguments) {
            Ok(WorktreeRequest::Enter { name, path }) => {
                self.enter_worktree(name, path, &origin.context.cwd, active)
                    .await
            }
            Ok(WorktreeRequest::Exit {
                action,
                discard_changes,
            }) => {
                self.exit_worktree(action, discard_changes, &origin.context.cwd, active)
                    .await
            }
            Err(error) => Err(error.into()),
        };
        match result {
            Ok(response) => ToolOutput::ok("").with_response(response),
            Err(error) => ToolOutput::rejected(error),
        }
    }

    async fn enter_worktree(
        &self,
        name: Option<&str>,
        path: Option<&str>,
        original: &Path,
        active: Option<&Active>,
    ) -> Result<Value, String> {
        if let Some(active) = active {
            active
                .checkout
                .verify()
                .map_err(|error| error.to_string())?;
        }
        let rules = &self.setup.settings.permissions;
        let (checkout, verb) = if let Some(path) = path {
            if path.is_empty() {
                return Err("Provide the path to a linked Git worktree.".into());
            }
            let cwd = active.map_or(original, |active| active.checkout.path.as_path());
            let path = rules
                .change_directory_target(cwd, Path::new(path))
                .map_err(|error| error.to_string())?;
            if !rules.permits_context_file(&path) {
                return Err("Read permissions block this worktree.".into());
            }
            let checkout = SessionCheckout::existing(
                original,
                cwd,
                path,
                active.map(|active| &active.checkout),
            )
            .map_err(|error| error.to_string())?;
            (checkout, "Entered")
        } else {
            if active.is_some() {
                return Err("Already in a worktree. Pass path to switch worktrees or exit before creating one.".into());
            }
            if rules.sandbox_mode(self.setup.mode) == PermissionMode::ReadOnly {
                return Err("Creating a worktree requires write permission.".into());
            }
            let config = crate::claude_config_dir();
            if !crate::settings::workspace_trusted(original, config.as_deref()) {
                return Err("Workspace trust not yet accepted. Open noa-code in this directory and accept the workspace trust prompt.".into());
            }
            let directories = &self.setup.settings.directories;
            if directories
                .worktree_hooks(hooks::Event::Create)
                .next()
                .is_some()
            {
                (
                    SessionCheckout::hooked(original, name, directories.clone(), rules).await?,
                    "Created",
                )
            } else {
                let repository = Repository::open(original).map_err(|error| error.to_string())?;
                let (checkout, existing) = SessionCheckout::named(
                    &repository,
                    name,
                    self.setup.settings.worktree_uses_head(),
                    |_, source, destination| {
                        rules.permits_context_file(source)
                            && rules.permits_confirmed_file_update(
                                original,
                                destination,
                                self.setup.mode,
                                &self.setup.protected,
                            )
                    },
                )
                .await
                .map_err(|error| error.to_string())?;
                (checkout, if existing { "Resumed" } else { "Created" })
            }
        };
        let runtime = self.setup.runtime(
            checkout.path.clone(),
            Some(WorktreePaths {
                origin: checkout.origin.clone(),
                root: checkout.path.clone(),
            }),
        )?;
        let mut result = json!({
            "worktreePath":checkout.path.to_string_lossy(),
            "message":format!("{verb} worktree at {}. The session is now working there.", checkout.path.display()),
        });
        if let Some(branch) = &checkout.branch {
            result["worktreeBranch"] = json!(branch);
        }
        self.set_active(Some(Active { runtime, checkout }));
        Ok(result)
    }

    async fn exit_worktree(
        &self,
        action: ExitAction,
        discard_changes: bool,
        original: &Path,
        active: Option<&Active>,
    ) -> Result<Value, String> {
        let active = active.ok_or("There is no active EnterWorktree session to exit.")?;
        let checkout = &active.checkout;
        let fallback = if original.canonicalize().as_deref().ok() == Some(original) {
            None
        } else {
            let destination = self
                .setup
                .settings
                .permissions
                .change_directory_target(&checkout.path, &checkout.main)
                .map_err(|error| {
                    format!("Cannot restore the original working directory: {error}")
                })?;
            Some(self.setup.runtime(destination, None)?)
        };
        let restored = fallback
            .as_ref()
            .map_or(original, |runtime| &runtime.context.cwd);
        let mut result = json!({
            "originalCwd": original.to_string_lossy(),
            "restoredCwd": restored.to_string_lossy(),
            "originalCwdMissing": fallback.is_some(),
            "worktreePath": checkout.path.to_string_lossy(),
        });
        if let Some(branch) = &checkout.branch {
            result["worktreeBranch"] = json!(branch);
        }
        match action {
            ExitAction::Keep => {
                result["action"] = json!("keep");
                result["message"] = json!(format!(
                    "Exited worktree. Your work is preserved at {}. The session is back in {}.",
                    checkout.path.display(),
                    restored.display()
                ));
            }
            ExitAction::Remove => {
                if self
                    .setup
                    .settings
                    .permissions
                    .sandbox_mode(self.setup.mode)
                    == PermissionMode::ReadOnly
                {
                    return Err("Removing a worktree requires write permission.".into());
                }
                let removal = checkout
                    .prepare_removal(discard_changes)
                    .map_err(|error| error.to_string())?;
                let running = self.running_jobs(&checkout.path);
                if !running.is_empty() {
                    if !discard_changes {
                        return Err("Worktree has running background tasks. Stop them first or set discard_changes: true.".into());
                    }
                    self.setup.tasks.stop_tasks_and_wait(&running).await;
                }
                let changes = removal.remove().await.map_err(|error| error.to_string())?;
                result["action"] = json!("remove");
                result["discardedFiles"] = json!(changes.files);
                result["discardedCommits"] = json!(changes.commits);
                let branch_note = if changes.kept_branch {
                    " The branch was kept."
                } else {
                    ""
                };
                result["message"] = if changes.kept_worktree {
                    json!(format!(
                        "Exited worktree and kept the directory at {}. The session is back in {}.",
                        checkout.path.display(),
                        restored.display(),
                    ))
                } else {
                    json!(format!(
                        "Exited and removed worktree at {}. The session is back in {}.{branch_note}",
                        checkout.path.display(),
                        restored.display(),
                    ))
                };
            }
        }
        if let Some(fallback) = fallback {
            *self.origin.lock().expect("MCP original workspace") = Arc::new(fallback);
        }
        self.set_active(None);
        Ok(result)
    }

    pub(super) fn record_job(&self, name: &str, output: &ToolOutput, cwd: &Path) {
        let field = match name {
            "Bash" => "backgroundTaskId",
            "Monitor" => "taskId",
            _ => return,
        };
        if let ToolDisposition::Completed(Some(response)) = &output.disposition
            && let Some(id) = response[field].as_str()
        {
            let mut jobs = self.setup.jobs.lock().expect("MCP worktree jobs");
            jobs.retain(|id, _| self.setup.tasks.task_is_running(id));
            jobs.insert(id.to_owned(), cwd.to_owned());
        }
    }

    fn running_jobs(&self, cwd: &Path) -> Vec<String> {
        let mut jobs = self.setup.jobs.lock().expect("MCP worktree jobs");
        jobs.retain(|id, _| self.setup.tasks.task_is_running(id));
        jobs.iter()
            .filter(|(_, path)| *path == cwd)
            .map(|(id, _)| id.clone())
            .collect()
    }
}

enum WorktreeRequest<'a> {
    Enter {
        name: Option<&'a str>,
        path: Option<&'a str>,
    },
    Exit {
        action: ExitAction,
        discard_changes: bool,
    },
}

enum ExitAction {
    Keep,
    Remove,
}

impl<'a> WorktreeRequest<'a> {
    fn parse(tool: &str, arguments: &'a Map<String, Value>) -> Result<Self, &'static str> {
        if tool == ENTER_WORKTREE {
            if arguments
                .iter()
                .any(|(key, value)| !matches!(key.as_str(), "name" | "path") || !value.is_string())
            {
                return Err("EnterWorktree accepts a string name or path.");
            }
            let name = arguments.get("name").and_then(Value::as_str);
            let path = arguments.get("path").and_then(Value::as_str);
            if name.is_some() && path.is_some() {
                return Err("Provide at most one of name and path.");
            }
            return Ok(Self::Enter { name, path });
        }
        if arguments
            .keys()
            .any(|key| !matches!(key.as_str(), "action" | "discard_changes"))
        {
            return Err("ExitWorktree accepts action and discard_changes.");
        }
        let action = match arguments.get("action").and_then(Value::as_str) {
            Some("keep") => ExitAction::Keep,
            Some("remove") => ExitAction::Remove,
            _ => return Err("ExitWorktree action must be keep or remove."),
        };
        let discard_changes = arguments
            .get("discard_changes")
            .map_or(Some(false), Value::as_bool)
            .ok_or("ExitWorktree discard_changes must be a boolean.")?;
        Ok(Self::Exit {
            action,
            discard_changes,
        })
    }
}

pub(super) fn worktree_spec(name: &str) -> ToolSpec {
    let (description, properties, required) = if name == ENTER_WORKTREE {
        (
            "Create a Git worktree or switch to an existing linked worktree.",
            json!({
                "name":{"type":"string","description":"Optional name for a new worktree. Leave out to generate a name."},
                "path":{"type":"string","description":"Path to a registered linked worktree. Provide either path or name."},
            }),
            json!([]),
        )
    } else {
        (
            "Return to the original workspace and keep or remove the active worktree.",
            json!({
                "action":{"type":"string","enum":["keep","remove"]},
                "discard_changes":{"type":"boolean","description":"Required to remove a worktree containing local changes, unmerged commits, or running tasks."},
            }),
            json!(["action"]),
        )
    };
    ToolSpec {
        name: name.into(),
        description: description.into(),
        input_schema: json!({
            "type":"object","properties":properties,"required":required,"additionalProperties":false,
        }),
    }
}
