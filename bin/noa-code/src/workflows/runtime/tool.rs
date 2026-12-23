use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec, async_trait};
use noa_code_tools::{Approval, LocalPlugin, PermissionRules};
use serde_json::{Value, json};

use super::{
    LaunchOptions, LaunchedWorkflow, WORKFLOW_TOOL_NAME, WorkflowAgentExecutor, WorkflowRegistry,
};
use crate::background_tasks;
use crate::js_sandbox::parse_workflow_script;
use crate::workflows::SizeGuideline;
use crate::workflows::catalog::{SavedWorkflow, WorkflowSource, discover_workflows};

#[derive(Clone)]
pub(crate) struct WorkflowTool {
    pub registry: WorkflowRegistry,
    pub executor: Arc<dyn WorkflowAgentExecutor>,
    pub background: background_tasks::Tasks,
    pub rules: Arc<PermissionRules>,
    pub approve: Approval,
    pub user_config: Option<PathBuf>,
    pub plugins: Vec<LocalPlugin>,
    pub project_trusted: bool,
    pub consents: Option<PathBuf>,
    pub interactive: bool,
    pub can_read_files: bool,
    pub storage_dir: Option<PathBuf>,
    pub max_concurrent: usize,
    pub prefix_stagger: Duration,
    pub size_guideline: SizeGuideline,
    pub size_guideline_explicit: bool,
    pub ultracode: bool,
    pub default_model: String,
    pub default_effort: String,
}

#[async_trait]
impl Tool for WorkflowTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: WORKFLOW_TOOL_NAME.into(),
            description: "Run a dynamic workflow: a JavaScript script that orchestrates many subagents in the background using agent(), parallel(), pipeline(), phase(), and log().".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "script": {
                        "type": "string",
                        "description": "Inline workflow script beginning with `export const meta = { name, description }` as a plain literal object."
                    },
                    "name": {
                        "type": "string",
                        "description": "Name of a bundled, saved, or plugin workflow."
                    },
                    "scriptPath": {
                        "type": "string",
                        "description": "Path to a workflow script file on disk. Takes precedence over script and name."
                    },
                    "args": {
                        "description": "Structured JSON input exposed to the script as the global `args`."
                    },
                    "resumeFromRunId": {
                        "type": "string",
                        "description": "Prior workflow run ID from this session to resume with cached completed agent results."
                    },
                    "title": { "type": "string" },
                    "description": { "type": "string" }
                }
            }),
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let catalog = discover_workflows(
            &cx.cwd,
            self.user_config.as_deref(),
            &self.plugins,
            self.project_trusted,
        );
        let (script, resolved_path, saved) = match self.resolve_script(&input, cx, &catalog) {
            Ok(resolved) => resolved,
            Err(output) => return output,
        };

        let parsed = match parse_workflow_script(&script) {
            Ok(parsed) => parsed,
            Err(error) => return ToolOutput::error(error),
        };
        let same_script_as: Vec<String> = if saved.is_some() {
            Vec::new()
        } else {
            catalog
                .iter()
                .filter(|workflow| {
                    parse_workflow_script(&workflow.script)
                        .is_ok_and(|known| known.body.trim() == parsed.body.trim())
                })
                .map(|workflow| workflow.command_name.clone())
                .collect()
        };
        let consented = self.ultracode
            || crate::consents::given(
                self.consents.as_deref(),
                crate::consents::WORKFLOW_AUTO_LAUNCH,
            );
        match self
            .rules
            .authorize_workflow(
                saved.as_deref(),
                &same_script_as,
                self.approve,
                &input,
                (consented, self.interactive),
            )
            .await
        {
            Err(output) => return output,
            Ok(true) => {
                if let Some(path) = &self.consents {
                    let _ = crate::consents::record(path, crate::consents::WORKFLOW_AUTO_LAUNCH);
                }
            }
            Ok(false) => {}
        }

        let options = self.launch_options(&input, cx, script, resolved_path);
        match self
            .registry
            .start_run(options, self.executor.clone(), Some(&self.background))
        {
            Ok(launched) => launched_output(launched),
            Err(error) => ToolOutput::error(error),
        }
    }
}

type ResolvedScript = (String, Option<PathBuf>, Option<String>);

impl WorkflowTool {
    fn resolve_script(
        &self,
        input: &Value,
        cx: &ToolContext,
        catalog: &[SavedWorkflow],
    ) -> Result<ResolvedScript, ToolOutput> {
        let script_path_arg = input
            .get("scriptPath")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let inline_script = input
            .get("script")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let named = input
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if let Some(raw_path) = script_path_arg {
            self.read_script_file(raw_path, cx, catalog)
        } else if let Some(script) = inline_script {
            Ok((script.to_owned(), None, None))
        } else if let Some(name) = named {
            let normalized = name.trim_start_matches('/');
            let Some(found) = catalog
                .iter()
                .find(|workflow| workflow.command_name == normalized)
            else {
                return Err(ToolOutput::error(format!(
                    "Workflow `{name}` was not found."
                )));
            };
            Ok((
                found.script.clone(),
                workflow_path(found).cloned(),
                Some(found.command_name.clone()),
            ))
        } else {
            Err(ToolOutput::error(
                "Workflow requires at least one of `script`, `name`, or `scriptPath`.",
            ))
        }
    }

    fn read_script_file(
        &self,
        raw_path: &str,
        cx: &ToolContext,
        catalog: &[SavedWorkflow],
    ) -> Result<ResolvedScript, ToolOutput> {
        if !self.can_read_files {
            return Err(ToolOutput::error(
                "Workflow `scriptPath` requires the Read tool to be available in this session.",
            ));
        }
        let path = Path::new(raw_path);
        let full = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cx.cwd.join(path)
        };
        if !self.rules.permits_read_without_prompt(&cx.cwd, &full) {
            return Err(ToolOutput::rejected(format!(
                "Cannot start workflow script {}: a workflow can start only from a script file the session is already allowed to read. Add its directory with /add-dir or a Read allow rule first.",
                full.display()
            )));
        }
        let text = fs::read_to_string(&full).map_err(|error| {
            ToolOutput::error(format!(
                "Cannot read workflow script {}: {error}",
                full.display()
            ))
        })?;
        let canonical = full.canonicalize().ok();
        let saved = catalog
            .iter()
            .find(|workflow| {
                canonical.is_some()
                    && workflow_path(workflow).and_then(|path| path.canonicalize().ok())
                        == canonical
            })
            .map(|workflow| workflow.command_name.clone());
        Ok((text, Some(full), saved))
    }

    fn launch_options(
        &self,
        input: &Value,
        cx: &ToolContext,
        script: String,
        script_path: Option<PathBuf>,
    ) -> LaunchOptions {
        let args = input.get("args").filter(|value| !value.is_null()).cloned();
        let resume_from_run_id = input
            .get("resumeFromRunId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        LaunchOptions {
            script,
            script_path,
            args,
            resume_from_run_id,
            max_concurrent: self.max_concurrent,
            prefix_stagger: self.prefix_stagger,
            size_guideline: self.size_guideline,
            size_guideline_explicit: self.size_guideline_explicit,
            ultracode: self.ultracode,
            storage_dir: self.storage_dir.clone(),
            cwd: cx.cwd.clone(),
            default_model: self.default_model.clone(),
            default_effort: self.default_effort.clone(),
        }
    }
}

fn launched_output(launched: LaunchedWorkflow) -> ToolOutput {
    let mut payload = json!({
        "status": "async_launched",
        "taskId": launched.task_id,
        "taskType": "local_workflow",
        "workflowName": launched.workflow_name,
        "runId": launched.run_id,
        "summary": format!(
            "Workflow {} ({}) launched in background. Run /workflows to watch progress.",
            launched.run_id, launched.workflow_name
        ),
    });
    if let Some(path) = launched.script_path {
        payload["scriptPath"] = json!(path.to_string_lossy());
    }
    ToolOutput::ok(payload.to_string())
}

fn workflow_path(workflow: &SavedWorkflow) -> Option<&PathBuf> {
    match &workflow.source {
        WorkflowSource::Project(path)
        | WorkflowSource::Personal(path)
        | WorkflowSource::Plugin { path, .. } => Some(path),
        WorkflowSource::Bundled => None,
    }
}
