use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use noa_code_core::{ToolContext, ToolDiagnostics, async_trait};
use noa_code_tools::FileChangeFeedback;
use reqwest::Url;

use super::{LanguageTool, timeout, wire};

const DIAGNOSTICS_WAIT: Duration = Duration::from_millis(1500);
const DIAGNOSTICS_DEADLINE: Duration = Duration::from_secs(5);
const DIAGNOSTICS_DRAIN: Duration = Duration::from_millis(30);
const DIAGNOSTIC_DETAIL_LIMIT: usize = 30_000;

#[async_trait]
impl FileChangeFeedback for LanguageTool {
    fn read_before_change(
        &self,
        requested: &Path,
        actual: &Path,
        cx: &ToolContext,
    ) -> Option<String> {
        self.edit_source(requested, actual, cx)
            .map(|(_, source)| source.text)
    }

    async fn diagnostics(
        &self,
        requested: &Path,
        actual: &Path,
        previous: Option<&str>,
        cx: &ToolContext,
    ) -> Option<ToolDiagnostics> {
        let (server, document) = self.edit_source(requested, actual, cx)?;
        if previous == Some(document.text.as_str()) {
            return None;
        }
        let wait = DIAGNOSTICS_WAIT.min(timeout(document.config.request_timeout) / 3);
        let state = self.connection(&server).ok()?;
        let issues = tokio::time::timeout(DIAGNOSTICS_DEADLINE, async {
            state
                .lock()
                .await
                .with_connection(&document, async |connection| {
                    let uri = document.uri.as_str();
                    if let Some(previous) = previous
                        && !connection.has_diagnostics(uri, previous)
                    {
                        connection
                            .sync_document(uri, &document.language, previous)
                            .await?;
                        connection.diagnostics(uri, None, wait).await?;
                    } else {
                        connection
                            .drain_diagnostics(wait.min(DIAGNOSTICS_DRAIN))
                            .await?;
                    }
                    connection
                        .sync_document(uri, &document.language, &document.text)
                        .await?;
                    connection
                        .diagnostics(uri, Some(&document.text), wait)
                        .await
                })
                .await
        })
        .await
        .ok()?
        .ok()?;
        let mut files = BTreeMap::<PathBuf, Vec<wire::Diagnostic>>::new();
        for (uri, issues) in issues {
            if let Ok(url) = Url::parse(&uri)
                && let Ok(path) = url.to_file_path()
                && let Ok((_, allowed)) = self.open_source(&path, cx)
            {
                files.entry(allowed).or_default().extend(issues);
            }
        }
        if files.is_empty() {
            return None;
        }
        Some(render_diagnostics(files))
    }
}

fn render_diagnostics(files: BTreeMap<PathBuf, Vec<wire::Diagnostic>>) -> ToolDiagnostics {
    let count: usize = files.values().map(Vec::len).sum();
    let file_count = files.len();
    let noun = if count == 1 { "issue" } else { "issues" };
    let file_noun = if file_count == 1 { "file" } else { "files" };
    let summary = format!("Found {count} new diagnostic {noun} in {file_count} {file_noun}");
    let mut details = String::new();
    let mut rendered = 0;
    'files: for (path, issues) in files {
        for (index, issue) in issues.into_iter().enumerate() {
            if details.len() >= DIAGNOSTIC_DETAIL_LIMIT {
                break 'files;
            }
            if index == 0 {
                writeln!(details, "{}", path.display()).expect("write to string");
            }
            let level = if issue.severity == 1 {
                "error"
            } else {
                "warning"
            };
            let message = serde_json::to_string(&issue.message).expect("serialize diagnostic text");
            writeln!(
                details,
                "  {}:{} {level} {message}",
                issue.line, issue.column
            )
            .expect("write to string");
            rendered += 1;
        }
    }
    if rendered < count {
        writeln!(
            details,
            "[{} additional diagnostics omitted]",
            count - rendered
        )
        .expect("write to string");
    }
    ToolDiagnostics { summary, details }
}
