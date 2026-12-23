use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use noa_code_tools::LocalPlugin;

use crate::js_sandbox::{WorkflowMeta, parse_workflow_script};

pub(crate) const BUNDLED_DEEP_RESEARCH_NAME: &str = "deep-research";

pub(crate) const BUNDLED_DEEP_RESEARCH_SCRIPT: &str = r#"export const meta = {
  name: 'deep-research',
  description: 'Fan out web searches on a question, fetch and cross-check sources, and synthesize a cited report',
  phases: ['Plan Angles', 'Search & Fetch', 'Cross-Check Claims', 'Synthesize Report'],
}

const question = typeof args === 'string'
  ? args
  : args && typeof args === 'object' && typeof args.question === 'string'
    ? args.question
    : JSON.stringify(args ?? '');

phase('Plan Angles');
log('Planning independent research angles');
const plan = await agent(
  `Break down this research question into 3 to 5 independent search angles with concrete queries.\nQuestion: ${question}`,
  {
    label: 'plan-angles',
    schema: {
      type: 'object',
      required: ['angles'],
      additionalProperties: false,
      properties: {
        angles: {
          type: 'array',
          items: { type: 'string' },
        },
      },
    },
  },
);

const angles = Array.isArray(plan && plan.angles) && plan.angles.length > 0
  ? plan.angles
  : [question];

phase('Search & Fetch');
log(`Investigating ${angles.length} angles in parallel`);
const findings = await pipeline(angles, (angle, idx) =>
  agent(
    `Investigate this angle for the question "${question}". Use WebSearch and WebFetch when available, collect primary sources with URLs, and return structured claims.\nAngle: ${angle}`,
    {
      label: `angle-${idx + 1}`,
      schema: {
        type: 'object',
        required: ['claims'],
        additionalProperties: false,
        properties: {
          claims: {
            type: 'array',
            items: {
              type: 'object',
              required: ['claim', 'sources'],
              additionalProperties: false,
              properties: {
                claim: { type: 'string' },
                sources: { type: 'array', items: { type: 'string' } },
              },
            },
          },
        },
      },
    },
  ),
);

const allClaims = findings
  .filter(Boolean)
  .flatMap((entry) => (Array.isArray(entry.claims) ? entry.claims : []));

phase('Cross-Check Claims');
log(`Cross-checking ${allClaims.length} claims`);
const verified = await pipeline(allClaims, (item, idx) =>
  agent(
    `Adversarially verify this claim against its cited sources. Mark status as "verified", "refuted", or "unverified" (use "unverified" if sources cannot be checked).\nClaim: ${item.claim}\nSources: ${JSON.stringify(item.sources)}`,
    {
      label: `verify-${idx + 1}`,
      schema: {
        type: 'object',
        required: ['claim', 'status', 'sources'],
        additionalProperties: false,
        properties: {
          claim: { type: 'string' },
          status: { type: 'string', enum: ['verified', 'refuted', 'unverified'] },
          sources: { type: 'array', items: { type: 'string' } },
          note: { type: 'string' },
        },
      },
    },
  ),
);

const surviving = verified
  .filter(Boolean)
  .filter((entry) => entry.status !== 'refuted');

phase('Synthesize Report');
log('Synthesizing final cited report');
const report = await agent(
  `Write a concise, well-cited report answering "${question}". Include verified claims with their source URLs, clearly mark any "unverified" claims as unverified, and omit refuted claims.\nData: ${JSON.stringify(surviving)}`,
  { label: 'synthesize-report' },
);

return report;
"#;

pub(crate) const WORKFLOW_AUTHORING_SKILL_BODY: &str = r#"# Dynamic Workflow Authoring Reference

A dynamic workflow is a JavaScript file that orchestrates subagents in an isolated runtime.

## Script Structure
- Start with `export const meta = { name: '...', description: '...', phases: ['...'] }` as the very first statement.
- `meta` must be a plain object literal (string/number/boolean/array/object literals only; no variables, spreads, or function calls).
- The script body runs with top-level `await` and top-level `return`.
- Do not use `import()` or `import` declarations; module loading is disabled.
- Do not call `Date.now()`, `Math.random()`, or `new Date()` without arguments; they throw to preserve deterministic replay. Pass timestamps via `args`.

## Globals and Primitives
- `args`: structured JSON input passed to the workflow (or `undefined` when omitted).
- `phase(title)`: group subsequent agents under a progress phase title.
- `log(message)`: show a progress message above the phases in `/workflows`.
- `agent(prompt, options?)`: run one subagent and resolve its text or structured JSON output.
  - `options`: `{ label?, model?, effort?, agentType?, tools?, schema?, stallMs?, cwd? }`.
  - When `schema` is provided, the schema is validated for contradictions before launching, and output validation retries up to `MAX_STRUCTURED_OUTPUT_RETRIES` (default 5).
  - Directly awaited `agent()` throws on unrecoverable error; inside `parallel()` or `pipeline()`, failed or stopped slots resolve to `null`.
- `parallel(tasks)`: run up to 4,096 tasks concurrently, preserving order (`null` for failed/stopped items).
- `pipeline(items, fn)`: map up to 4,096 items concurrently through `fn(item, index)`, preserving order (`null` for failed/stopped items).

## Limits & Replay
- Maximum 1,000 `agent()` calls per run.
- Maximum 4,096 items per `parallel()` or `pipeline()` call.
- Concurrency is bounded by `CLAUDE_CODE_WORKFLOW_MAX_CONCURRENT_AGENTS` (default `min(cpus, 16)`, range `1..=256`).
- Same-prefix siblings stagger by up to `CLAUDE_CODE_WORKFLOW_PREFIX_STAGGER_MS` (default 5000ms) for prompt caching.
- Relaunching with `resumeFromRunId` replays completed agents with unchanged inputs in start order and re-runs from the first changed or failed agent onward.
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorkflowSource {
    Bundled,
    Project(PathBuf),
    Personal(PathBuf),
    Plugin { plugin: String, path: PathBuf },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SavedWorkflow {
    pub command_name: String,
    pub meta: WorkflowMeta,
    pub source: WorkflowSource,
    pub script: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveLocation {
    Project,
    Personal,
}

pub(crate) fn find_repo_root(cwd: &Path) -> PathBuf {
    for ancestor in cwd.ancestors() {
        if ancestor.join(".git").exists() {
            return ancestor.to_path_buf();
        }
    }
    cwd.to_path_buf()
}

pub(crate) fn project_workflow_dirs(cwd: &Path) -> Vec<PathBuf> {
    let root = find_repo_root(cwd);
    let mut dirs = Vec::new();
    for ancestor in cwd.ancestors() {
        dirs.push(ancestor.join(".claude").join("workflows"));
        if ancestor == root {
            break;
        }
    }
    dirs
}

pub(crate) fn personal_workflow_dir(user_config: Option<&Path>) -> Option<PathBuf> {
    user_config.map(|dir| dir.join("workflows"))
}

pub(crate) fn discover_workflows(
    cwd: &Path,
    user_config: Option<&Path>,
    plugins: &[LocalPlugin],
    project_trusted: bool,
) -> Vec<SavedWorkflow> {
    let mut by_name: BTreeMap<String, SavedWorkflow> = BTreeMap::new();

    if let Ok(parsed) = parse_workflow_script(BUNDLED_DEEP_RESEARCH_SCRIPT) {
        by_name.insert(
            BUNDLED_DEEP_RESEARCH_NAME.to_owned(),
            SavedWorkflow {
                command_name: BUNDLED_DEEP_RESEARCH_NAME.to_owned(),
                meta: parsed.meta,
                source: WorkflowSource::Bundled,
                script: BUNDLED_DEEP_RESEARCH_SCRIPT.to_owned(),
            },
        );
    }

    if let Some(dir) = personal_workflow_dir(user_config) {
        for (path, script, meta) in load_workflow_dir(&dir) {
            by_name.insert(
                meta.name.clone(),
                SavedWorkflow {
                    command_name: meta.name.clone(),
                    meta,
                    source: WorkflowSource::Personal(path),
                    script,
                },
            );
        }
    }

    let mut project_dirs = if project_trusted {
        project_workflow_dirs(cwd)
    } else {
        Vec::new()
    };
    project_dirs.reverse();
    for dir in project_dirs {
        for (path, script, meta) in load_workflow_dir(&dir) {
            by_name.insert(
                meta.name.clone(),
                SavedWorkflow {
                    command_name: meta.name.clone(),
                    meta,
                    source: WorkflowSource::Project(path),
                    script,
                },
            );
        }
    }

    for plugin in plugins {
        for dir in plugin_workflow_dirs(plugin) {
            for (path, script, meta) in load_workflow_dir(&dir) {
                let command_name = format!("{}:{}", plugin.name(), meta.name);
                by_name.insert(
                    command_name.clone(),
                    SavedWorkflow {
                        command_name,
                        meta,
                        source: WorkflowSource::Plugin {
                            plugin: plugin.name().to_owned(),
                            path,
                        },
                        script,
                    },
                );
            }
        }
    }

    by_name.into_values().collect()
}

pub(crate) fn find_workflow(
    name: &str,
    cwd: &Path,
    user_config: Option<&Path>,
    plugins: &[LocalPlugin],
    project_trusted: bool,
) -> Option<SavedWorkflow> {
    let normalized = name.trim().trim_start_matches('/');
    discover_workflows(cwd, user_config, plugins, project_trusted)
        .into_iter()
        .find(|workflow| workflow.command_name == normalized)
}

fn plugin_workflow_dirs(plugin: &LocalPlugin) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let default_dir = plugin.root().join("workflows");
    if default_dir.is_dir() {
        dirs.push(default_dir);
    }
    let manifest_path = plugin.root().join(".claude-plugin").join("plugin.json");
    if let Ok(text) = fs::read_to_string(&manifest_path)
        && let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&text)
        && let Some(field) = manifest.get("workflows")
    {
        match field {
            serde_json::Value::String(rel) => {
                let path = plugin.root().join(rel);
                if path.exists() && !dirs.contains(&path) {
                    dirs.push(path);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    if let Some(rel) = item.as_str() {
                        let path = plugin.root().join(rel);
                        if path.exists() && !dirs.contains(&path) {
                            dirs.push(path);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    dirs
}

fn load_workflow_dir(path: &Path) -> Vec<(PathBuf, String, WorkflowMeta)> {
    let mut found = Vec::new();
    if path.is_file() {
        if let Some(entry) = load_workflow_file(path) {
            found.push(entry);
        }
        return found;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return found;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("js"))
        })
        .collect();
    files.sort();
    for file in files {
        if let Some(entry) = load_workflow_file(&file) {
            found.push(entry);
        }
    }
    found
}

fn load_workflow_file(path: &Path) -> Option<(PathBuf, String, WorkflowMeta)> {
    let script = fs::read_to_string(path).ok()?;
    let parsed = parse_workflow_script(&script).ok()?;
    Some((path.to_path_buf(), script, parsed.meta))
}

pub(crate) fn valid_workflow_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

pub(crate) fn save_workflow(
    location: SaveLocation,
    cwd: &Path,
    user_config: Option<&Path>,
    name: &str,
    script: &str,
) -> Result<PathBuf, String> {
    let name = name.trim();
    if !valid_workflow_name(name) {
        return Err(format!(
            "Invalid workflow name `{name}`. Use letters, digits, hyphens, or underscores."
        ));
    }
    parse_workflow_script(script)?;

    let target_dir = match location {
        SaveLocation::Project => {
            let dirs = project_workflow_dirs(cwd);
            let existing = dirs
                .iter()
                .find(|dir| fs::symlink_metadata(dir).is_ok())
                .cloned();
            let dir =
                existing.unwrap_or_else(|| find_repo_root(cwd).join(".claude").join("workflows"));
            let claude_dir = dir
                .parent()
                .ok_or_else(|| "Invalid project workflow path.".to_owned())?;
            if is_symlink(claude_dir) {
                return Err(format!(
                    "Refusing to save workflow through symlinked directory {}.",
                    claude_dir.display()
                ));
            }
            if is_symlink(&dir) {
                return Err(format!(
                    "Refusing to save workflow through symlinked directory {}.",
                    dir.display()
                ));
            }
            dir
        }
        SaveLocation::Personal => personal_workflow_dir(user_config)
            .ok_or_else(|| "Personal workflow directory is unavailable.".to_owned())?,
    };

    let target_file = target_dir.join(format!("{name}.js"));
    if is_symlink(&target_file) {
        return Err(format!(
            "Refusing to overwrite symlinked workflow file {}.",
            target_file.display()
        ));
    }

    fs::create_dir_all(&target_dir)
        .map_err(|error| format!("Cannot create {}: {error}", target_dir.display()))?;
    fs::write(&target_file, script)
        .map_err(|error| format!("Cannot write {}: {error}", target_file.display()))?;
    Ok(target_file)
}
