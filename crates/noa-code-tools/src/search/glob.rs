use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde::Deserialize;
use serde_json::{Value, json};

use super::walk::search_tree;
use super::{GLOB_MAX_FILES, check_nul, search_path, search_timeout_error};
use crate::{Reader, parse, permissions};

#[derive(Default)]
pub struct Glob(pub(crate) Reader);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GlobInput {
    pattern: String,
    path: Option<String>,
}

#[async_trait]
impl Tool for Glob {
    fn available(&self) -> bool {
        self.0.rules.permits_tool("glob")
    }

    fn requires_serial_execution(&self) -> bool {
        self.0.rules.read_may_ask()
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "glob".into(),
            description: "List paths matching a glob pattern, newest files first.".into(),
            input_schema: json!({
                "type":"object", "properties":{"pattern":{"type":"string"}, "path":{"type":"string"}},
                "required":["pattern"], "additionalProperties":false,
            }),
        }
    }

    async fn run(&self, input: Value, cx: &ToolContext) -> ToolOutput {
        let (pattern, requested, root) = match self
            .0
            .authorize("Glob", cx, input, None, |input| {
                let input: GlobInput = parse(input)?;
                check_nul(&input.pattern, "pattern")?;
                if input.pattern.trim().is_empty() {
                    return Err(ToolOutput::rejected("glob expects a nonempty pattern"));
                }
                let path = search_path(cx, input.path.as_deref())?;
                Ok((input.pattern, path))
            })
            .await
        {
            Ok(target) => target,
            Err(error) => return error,
        };
        if !root.is_dir() {
            return ToolOutput::rejected("glob expects an existing directory");
        }
        let cwd = cx.cwd.clone();
        let rules = self.0.rules.clone();
        let options = GlobOptions {
            respect_ignore: std::env::var("CLAUDE_CODE_GLOB_NO_IGNORE").as_deref() == Ok("false"),
            include_hidden: rules.glob_hidden(),
            timeout: rules.glob_timeout(),
        };
        let timeout = options.timeout;
        match tokio::time::timeout(
            timeout,
            tokio::task::spawn_blocking(move || {
                glob(&pattern, &root, &requested, &cwd, rules, options)
            }),
        )
        .await
        {
            Ok(Ok(Ok(output))) => output,
            Ok(Ok(Err(error))) => ToolOutput::rejected(format!("invalid glob: {error}")),
            Ok(Err(error)) => ToolOutput::error(format!("glob failed: {error}")),
            Err(_) => search_timeout_error("glob", timeout),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct GlobOptions {
    pub(crate) respect_ignore: bool,
    pub(crate) include_hidden: bool,
    pub(crate) timeout: Duration,
}

impl Default for GlobOptions {
    fn default() -> Self {
        Self {
            respect_ignore: false,
            include_hidden: true,
            timeout: permissions::default_glob_timeout(),
        }
    }
}

pub(crate) fn glob(
    pattern: &str,
    root: &Path,
    requested: &Path,
    cwd: &Path,
    rules: Arc<permissions::PermissionRules>,
    options: GlobOptions,
) -> Result<ToolOutput, ignore::Error> {
    let started = Instant::now();
    let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
    builder.add_line(None, &format!("/{}", pattern.trim_start_matches('/')))?;
    let matcher = builder.build()?;
    let mut matched = BinaryHeap::new();
    let mut total = 0;
    let mut walk = search_tree(root, requested, rules, options.include_hidden);
    walk.hidden(!options.include_hidden);
    if !options.respect_ignore {
        walk.ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false);
    }
    for entry in walk.build().flatten() {
        if started.elapsed() >= options.timeout {
            return Ok(search_timeout_error("glob", options.timeout));
        }
        let path = entry.path();
        if !entry.file_type().is_some_and(|kind| kind.is_file())
            || !matcher.matched(path, false).is_ignore()
        {
            continue;
        }
        total += 1;
        let modified = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok());
        let name = path
            .strip_prefix(cwd)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned();
        matched.push(Reverse((modified, Reverse(name))));
        if matched.len() > GLOB_MAX_FILES {
            matched.pop();
        }
    }
    let filenames: Vec<_> = matched
        .into_sorted_vec()
        .into_iter()
        .map(|Reverse((_, Reverse(name)))| name)
        .collect();
    let truncated = total > filenames.len();
    let mut content = filenames.join("\n");
    if truncated {
        content.push_str(&format!(
            "\n[showing {GLOB_MAX_FILES} of {total} files; narrow the pattern or path]"
        ));
    } else if content.is_empty() {
        content = "no matches".into();
    }
    Ok(ToolOutput::ok(content).with_response(json!({
        "durationMs": started.elapsed().as_millis(),
        "numFiles": filenames.len(), "filenames": filenames, "truncated": truncated,
        "totalMatches": total, "countIsComplete": true
    })))
}
