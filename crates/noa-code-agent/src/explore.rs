use std::future::Future;
use std::pin::Pin;

use async_trait::async_trait;
use futures_util::future::join_all;
use noa_code_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

type Exploration = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;

#[derive(Clone)]
pub struct ExploreTask {
    pub task: String,
    pub worktree: bool,
}

pub struct Explore<F>(pub F);

#[async_trait]
impl<F> Tool for Explore<F>
where
    F: Fn(ExploreTask) -> Exploration + Send + Sync,
{
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "explore".into(),
            description: concat!(
                "Delegate up to four independent read-only repository questions in fresh contexts. ",
                "Each question must contain non-whitespace text and fit in 16,384 UTF-8 bytes. ",
                "Identical questions in the same call share one exploration. ",
                "Only summaries are returned. An optional worktree in Noa reads committed HEAD.",
            ).into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "tasks":{"type":"array","minItems":1,"maxItems":4,"items":{"type":"string","minLength":1}},
                    "worktree":{"type":"boolean"},
                },
                "required":["tasks"],"additionalProperties":false,
            }),
        }
    }

    async fn run(&self, input: Value, _: &ToolContext) -> ToolOutput {
        let invalid = || {
            ToolOutput::error(
                "provide 1–4 nonempty task strings (at most 16 KiB each) and an optional boolean worktree",
            )
        };
        let Some(input) = input.as_object() else {
            return invalid();
        };
        if input.keys().any(|key| key != "tasks" && key != "worktree") {
            return invalid();
        }
        let worktree = match input.get("worktree") {
            None => false,
            Some(value) => match value.as_bool() {
                Some(worktree) => worktree,
                None => return invalid(),
            },
        };
        let Some(tasks) = input.get("tasks").and_then(Value::as_array) else {
            return invalid();
        };
        let Some(tasks) = tasks.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else {
            return invalid();
        };
        if !(1..=4).contains(&tasks.len())
            || tasks
                .iter()
                .any(|task| task.trim().is_empty() || task.len() > 16_384)
        {
            return invalid();
        }
        let mut unique = Vec::new();
        let indices: Vec<_> = tasks
            .iter()
            .copied()
            .map(|task| {
                unique
                    .iter()
                    .position(|other| *other == task)
                    .unwrap_or_else(|| {
                        unique.push(task);
                        unique.len() - 1
                    })
            })
            .collect();
        let reports = join_all(unique.into_iter().map(|task| {
            (self.0)(ExploreTask {
                task: task.to_owned(),
                worktree,
            })
        }))
        .await;
        let failed = reports.iter().all(Result::is_err);
        let report_budget = noa_code_core::TOOL_RESULT_MAX_CHARS / indices.len();
        let reports: Vec<_> = indices
            .into_iter()
            .enumerate()
            .map(|(index, task)| {
                let (field, text) = match &reports[task] {
                    Ok(summary) => ("summary", summary),
                    Err(error) => ("error", error),
                };
                let mut chars = text.chars();
                let mut prefix: String = chars.by_ref().take(16_000).collect();
                let mut omitted = chars.count();
                loop {
                    let mut entry = json!({"task_number": index + 1, field: prefix});
                    if omitted > 0 {
                        entry["omitted_chars"] = json!(omitted);
                    }
                    if entry.to_string().chars().count() + 2 <= report_budget {
                        break entry;
                    }
                    let keep = prefix.chars().count() / 2;
                    let end = prefix.char_indices().nth(keep).unwrap().0;
                    omitted += prefix[end..].chars().count();
                    prefix.truncate(end);
                }
            })
            .collect();
        let report = json!(reports).to_string();
        if failed {
            ToolOutput::error(report)
        } else {
            ToolOutput::ok(report)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use futures_util::FutureExt;

    use super::*;

    #[tokio::test]
    async fn identical_questions_share_one_exploration_and_keep_each_task_number() {
        let calls = AtomicUsize::new(0);
        let tool = Explore(|task: ExploreTask| {
            calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move { Ok(task.task) }) as Exploration
        });
        let result = tool
            .run(
                json!({"tasks":["first","second","first","second"]}),
                &ToolContext { cwd: ".".into() },
            )
            .await;
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert!(!result.is_error);
        assert_eq!(
            serde_json::from_str::<Value>(&result.content).unwrap(),
            json!([
                {"task_number":1,"summary":"first"},
                {"task_number":2,"summary":"second"},
                {"task_number":3,"summary":"first"},
                {"task_number":4,"summary":"second"},
            ]),
        );
    }

    #[tokio::test]
    async fn exploration_does_not_normalize_questions_or_reuse_previous_runs() {
        let calls = AtomicUsize::new(0);
        let tool = Explore(|task: ExploreTask| {
            let attempt = calls.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move {
                if attempt == 0 {
                    Err("worker failed".into())
                } else {
                    Ok(format!("{}:{}:{attempt}", task.task, task.worktree))
                }
            }) as Exploration
        });
        let cx = ToolContext { cwd: ".".into() };
        let failed = tool.run(json!({"tasks":["task","task"]}), &cx).await;
        assert!(failed.is_error);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&failed.content).unwrap(),
            json!([
                {"task_number":1,"error":"worker failed"},
                {"task_number":2,"error":"worker failed"},
            ]),
        );
        let retried = tool.run(json!({"tasks":["task","task"]}), &cx).await;
        assert!(!retried.is_error);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            serde_json::from_str::<Value>(&retried.content).unwrap()[0]["summary"],
            "task:false:1",
        );
        let fresh = tool
            .run(
                json!({"tasks":["task"," task","task "],"worktree":true}),
                &cx,
            )
            .await;
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        assert_eq!(
            serde_json::from_str::<Value>(&fresh.content).unwrap(),
            json!([
                {"task_number":1,"summary":"task:true:2"},
                {"task_number":2,"summary":" task:true:3"},
                {"task_number":3,"summary":"task :true:4"},
            ]),
        );
    }

    #[test]
    fn cancelling_a_shared_exploration_drops_it_and_allows_a_new_run() {
        let active = Arc::new(());
        let calls = AtomicUsize::new(0);
        let tool = Explore(|_| {
            calls.fetch_add(1, Ordering::Relaxed);
            let active = active.clone();
            Box::pin(async move {
                let _active = active;
                std::future::pending().await
            }) as Exploration
        });
        for attempt in 1..=2 {
            assert!(
                tool.run(
                    json!({"tasks":["task","task"]}),
                    &ToolContext { cwd: ".".into() },
                )
                .now_or_never()
                .is_none()
            );
            assert_eq!(calls.load(Ordering::Relaxed), attempt);
            assert_eq!(Arc::strong_count(&active), 1);
        }
    }

    #[tokio::test]
    async fn long_reports_disclose_omissions_and_fit_the_tool_result_as_json() {
        let tool = Explore(|task: ExploreTask| {
            Box::pin(async move {
                Ok(match task.task.as_str() {
                    "exact" => "界".repeat(16_000),
                    "long" => "界".repeat(16_001),
                    _ => "\n".repeat(40_000),
                })
            }) as Exploration
        });
        assert!(tool.spec().description.contains("16,384 UTF-8 bytes"));
        let result = tool
            .run(
                json!({"tasks":["exact","long","escaped","escaped"]}),
                &ToolContext { cwd: ".".into() },
            )
            .await;
        let bounded = result.bounded(noa_code_core::TOOL_RESULT_MAX_CHARS);
        let reports: Value = serde_json::from_str(&bounded.content).unwrap();
        assert_eq!(
            reports[0]["summary"].as_str().unwrap().chars().count(),
            16_000
        );
        assert!(reports[0].get("omitted_chars").is_none());
        assert_eq!(reports[1]["omitted_chars"], 1);
        for report in &reports.as_array().unwrap()[2..] {
            assert_eq!(
                report["summary"].as_str().unwrap().chars().count() as u64
                    + report["omitted_chars"].as_u64().unwrap(),
                40_000
            );
        }
    }

    #[tokio::test]
    async fn exploration_keeps_task_order_and_reports_individual_failures() {
        let tool = Explore(|task: ExploreTask| {
            Box::pin(async move {
                assert!(task.worktree);
                if task.task == "first" {
                    Ok("summary".into())
                } else {
                    Err("worker failed".into())
                }
            }) as Exploration
        });
        let cx = ToolContext { cwd: ".".into() };
        let outcome = tool
            .run(json!({"tasks":["first","second"],"worktree":true}), &cx)
            .await;
        assert!(!outcome.is_error);
        assert_eq!(
            serde_json::from_str::<Value>(&outcome.content).unwrap(),
            json!([
                {"task_number":1,"summary":"summary"},{"task_number":2,"error":"worker failed"},
            ])
        );
        assert!(tool.run(json!({"tasks":[]}), &cx).await.is_error);
    }

    #[tokio::test]
    async fn question_limit_counts_utf8_bytes() {
        let tool = Explore(|_| Box::pin(async { Ok("ok".into()) }) as Exploration);
        let cx = ToolContext { cwd: ".".into() };
        let exact = "界".repeat(5_461) + "a";
        assert!(!tool.run(json!({"tasks":[exact]}), &cx).await.is_error);
        assert!(tool.run(json!({"tasks":[exact + "a"]}), &cx).await.is_error);
        assert!(tool.run(json!({"tasks":["  "]}), &cx).await.is_error);
    }
}
