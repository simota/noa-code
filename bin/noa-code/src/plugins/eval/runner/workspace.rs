use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use serde_json::{Value, json};

use super::super::cases::{self, Case, GraderKind};
use super::Runner;
use super::accounting::{CallRole, RunAccounting, RunLabel, RunMetrics};
use super::child::{Invocation, Prompt};
use super::grading::GraderVerdict;
use super::outcome::{Run, RunError};
use super::tools::{
    DEFAULT_TOOLS, EXPLICIT_TOOLS, grant_tool, mcp_tool_rule, tool_disallowed, tool_granted,
};

struct RunWorkspace {
    pub(super) directory: noa_code_tools::TempDir,
    pub(super) outer: fs::File,
    pub(super) contents: fs::File,
    pub(super) sealed: PathBuf,
}

impl RunWorkspace {
    pub(super) fn new() -> io::Result<Self> {
        let directory = noa_code_tools::tempdir()?;
        let sealed = directory.path().join("sealed");
        fs::create_dir(&sealed)?;
        for name in ["workspace", "home", "tmp"] {
            fs::create_dir(sealed.join(name))?;
        }
        let outer = fs::File::open(directory.path())?;
        let contents = fs::File::open(&sealed)?;
        Ok(Self {
            directory,
            outer,
            contents,
            sealed,
        })
    }

    fn keep(self) -> io::Result<PathBuf> {
        self.contents
            .set_permissions(fs::Permissions::from_mode(0o000))?;
        if let Err(error) = self
            .outer
            .set_permissions(fs::Permissions::from_mode(0o500))
        {
            self.contents
                .set_permissions(fs::Permissions::from_mode(0o700))?;
            return Err(error);
        }
        Ok(self.directory.keep())
    }
}

impl Runner<'_> {
    pub(super) async fn execute(
        &self,
        case: &Case,
        label: RunLabel<'_>,
        ablation: bool,
    ) -> Option<Run> {
        if self.interrupt.requested() || self.budget.hit() {
            return None;
        }
        let started = Instant::now();
        let started_at = crate::wall_clock::utc_timestamp(SystemTime::now());
        let accounting = RunAccounting {
            label,
            candidate: Mutex::default(),
            judge: Mutex::default(),
        };
        let result = self.run_and_grade(case, label, ablation, &accounting).await;
        let mut run = if self.interrupt.requested() {
            Run::failed("Eval interrupted".into())
        } else {
            result.unwrap_or_else(Run::failed)
        };
        run.metrics = RunMetrics {
            started_at,
            duration: started.elapsed(),
            candidate: accounting.candidate.into_inner().expect("candidate usage"),
            judge_cost: accounting.judge.into_inner().expect("judge usage").cost,
        };
        if self.options.json.is_none() {
            run.print_progress(label);
        }
        Some(run)
    }

    async fn run_and_grade(
        &self,
        case: &Case,
        label: RunLabel<'_>,
        ablation: bool,
        accounting: &RunAccounting<'_>,
    ) -> Result<Run, RunError> {
        let workspace = RunWorkspace::new().map_err(|error| error.to_string())?;
        let result = self
            .run_in_workspace(case, label.with, ablation, accounting, &workspace)
            .await;
        if self.options.keep_temp {
            let root = workspace.sealed.join("workspace");
            match workspace.keep() {
                Ok(base) => {
                    eprintln!(
                        "{} ({}) kept workspace: {}",
                        crate::tui::safe_text(&case.name),
                        label.arm(),
                        crate::tui::safe_text(&root.to_string_lossy())
                    );
                    eprintln!(
                        "To inspect the sealed workspace, set {} and its sealed subdirectory to mode 700.",
                        crate::tui::safe_text(&base.to_string_lossy())
                    );
                }
                Err(error) => eprintln!("Cannot keep eval workspace: {error}"),
            }
        }
        result
    }

    async fn run_in_workspace(
        &self,
        case: &Case,
        with: bool,
        ablation: bool,
        accounting: &RunAccounting<'_>,
        workspace: &RunWorkspace,
    ) -> Result<Run, RunError> {
        let disallowed = |tool: &str| tool_disallowed(self.options, case, tool);
        let mut tools: Vec<_> = DEFAULT_TOOLS
            .iter()
            .copied()
            .chain(
                EXPLICIT_TOOLS
                    .iter()
                    .copied()
                    .filter(|tool| tool_granted(self.options, tool)),
            )
            .filter(|tool| !disallowed(tool))
            .collect();
        if tools.contains(&"Bash") {
            return Err("Bash was granted, but plugin eval requires a sandbox that isolates host files and network access".into());
        }
        let grants: Vec<_> = self
            .options
            .allow_tools
            .iter()
            .map(String::as_str)
            .filter(|grant| !disallowed(grant_tool(grant)))
            .chain(DEFAULT_TOOLS.iter().copied().filter(|tool| {
                tools.contains(tool)
                    && case
                        .allow_tools
                        .iter()
                        .any(|requested| requested.eq_ignore_ascii_case(tool))
            }))
            .collect();
        let base = &workspace.sealed;
        let root = base.join("workspace");
        let home = base.join("home");
        let temp = base.join("tmp");
        let selected = case.plugins.as_ref().expect("scheduled plugin roots");
        let mut local_plugins = Vec::new();
        let mut declared = BTreeMap::<_, BTreeSet<_>>::new();
        let mut real_plugins = Vec::new();
        let mock_servers = case.mocks.as_ref().expect("scheduled mock configuration");
        for (index, source) in selected.iter().enumerate() {
            let plugin = self.plugins[source]
                .as_ref()
                .expect("scheduled plugin snapshot");
            for name in &plugin.declared {
                declared
                    .entry(name.clone())
                    .or_default()
                    .insert(plugin.name.as_str());
            }
            if with {
                let destination = base.join(format!("plugin-{index}"));
                let destination = match &plugin.root_skill_directory {
                    Some(name) => {
                        fs::create_dir(&destination).map_err(|error| error.to_string())?;
                        destination.join(name)
                    }
                    None => destination,
                };
                copy_snapshot(&plugin.path, &destination)?;
                local_plugins.push(destination);
                if self.real_servers
                    && plugin
                        .declared
                        .iter()
                        .any(|name| !mock_servers.contains(name))
                {
                    real_plugins.push(source.clone());
                }
            }
        }
        let context = case.context.as_ref().expect("scheduled eval context");
        if self.options.scaffold {
            self.interrupt
                .until(context.scaffold(&root, &home, &temp))
                .await
                .ok_or("Eval interrupted")??;
        }
        let deny_fixture_writes = context.stage(&root)?;
        let history = if context.history.is_empty() {
            None
        } else {
            let path = base.join("history.json");
            let file = fs::File::create(&path).map_err(|error| error.to_string())?;
            let messages: Vec<_> = context
                .history
                .iter()
                .map(noa_code_agent::model_wire::encode_message)
                .collect();
            serde_json::to_writer(file, &messages).map_err(|error| error.to_string())?;
            Some(path)
        };
        let initial_files = workspace_files(&root)?;
        let mocks = mock_servers.stage(self.binary, &base.join("mocks"), &declared, with)?;
        if let Some(mocks) = &mocks {
            tools.extend(mocks.tools.iter().map(String::as_str));
        }
        if !real_plugins.is_empty() {
            tools.extend(
                self.options
                    .allow_tools
                    .iter()
                    .filter(|rule| mcp_tool_rule(rule))
                    .map(String::as_str),
            );
        }
        let denied_rules: Vec<_> = case
            .deny_tools
            .iter()
            .chain(&self.options.disallow_tools)
            .filter(|rule| mcp_tool_rule(rule) || grant_tool(rule) != rule.as_str())
            .map(String::as_str)
            .collect();
        tools.retain(|tool| !disallowed(tool));
        let trace_path = workspace.directory.path().join("trace.jsonl");
        let eval = self
            .child(
                Invocation {
                    work: &root,
                    home: Some(&home),
                    temp: Some(&temp),
                    prompt: Prompt::Text(&case.prompt),
                    plugins: &local_plugins,
                    hook_plugins: if with { selected } else { &[] },
                    model: self.options.model.as_deref().or(case.model.as_deref()),
                    tools: &tools.join(","),
                    grants: &grants,
                    append: case.append_prompt.as_deref(),
                    turns: case.max_turns,
                    timeout: case.timeout,
                    env: &case.env,
                    mocks: mocks.as_ref(),
                    real_plugins: &real_plugins,
                    denied_rules: &denied_rules,
                    history: history.as_deref(),
                    deny_fixture_writes: &deny_fixture_writes,
                    trace_path: Some(&trace_path),
                },
                accounting,
                CallRole::Candidate,
            )
            .await?;
        if let Some(abort) = eval.abort {
            return Ok(Run {
                score: 0.0,
                error: None,
                graders: Vec::new(),
                skipped_paid: false,
                aborted: Some(abort),
                recordings: Vec::new(),
                metrics: RunMetrics::default(),
            });
        }
        let files: Vec<_> = workspace_files(&root)?
            .difference(&initial_files)
            .cloned()
            .collect();
        let mut score = 0.0;
        let mut weight = 0.0;
        let mut verdicts = Vec::new();
        let mut skipped_paid = false;
        let plugin_mocks = mock_servers.all_plugin_servers(&declared);
        let exclude = ablation
            && case
                .graders
                .iter()
                .any(|grader| !grader.with_only(plugin_mocks));
        for grader in &case.graders {
            let counted = !(exclude && grader.with_only(plugin_mocks));
            if !counted && !with {
                continue;
            }
            let verdict = self
                .grade(grader, &eval, &root, &files, accounting)
                .await
                .unwrap_or_else(|error| GraderVerdict::failed(error, Value::Null));
            skipped_paid |= verdict.error.is_some()
                && self.budget.hit()
                && matches!(
                    grader.kind,
                    GraderKind::Llm { .. } | GraderKind::Baseline { .. }
                );
            if counted {
                weight += grader.weight;
                if verdict.passed {
                    score += grader.weight;
                }
            }
            let mut row = json!({
                "name": grader.name,
                "passed": verdict.passed,
                "weight": grader.weight,
                "withOnly": grader.with_only(plugin_mocks),
                "scored": counted,
                "includedInScore": counted,
                "explanation": verdict.explanation,
                "error": verdict.error,
            });
            if !verdict.evidence.is_null() {
                row["evidence"] = verdict.evidence;
            }
            verdicts.push(row);
        }
        Ok(Run {
            score: if weight == 0.0 { 1.0 } else { score / weight },
            error: eval.error,
            graders: verdicts,
            skipped_paid,
            aborted: None,
            recordings: eval.recordings,
            metrics: RunMetrics::default(),
        })
    }
}

fn workspace_files(root: &Path) -> Result<BTreeSet<String>, String> {
    let mut dirs = vec![root.to_owned()];
    let mut files = BTreeSet::new();
    while let Some(directory) = dirs.pop() {
        for path in cases::children(&directory)? {
            let kind = path.symlink_metadata().map_err(|error| error.to_string())?;
            if kind.is_dir() {
                dirs.push(path);
            } else {
                files.insert(
                    path.strip_prefix(root)
                        .expect("workspace file")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
    }
    Ok(files)
}

fn copy_snapshot(source: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir(destination).map_err(|error| error.to_string())?;
    for path in cases::children(source)? {
        let target = destination.join(path.file_name().expect("snapshot entry name"));
        if path.is_dir() {
            copy_snapshot(&path, &target)?;
        } else {
            fs::copy(&path, target).map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}
