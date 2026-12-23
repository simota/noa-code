use noa_code_core::ToolOutput;
use serde_json::{Map, Value, json};

use super::STATUSES;
use super::changes::{
    outstanding_blockers, project, reserve_task, save_new_task, saved_tasks, string, update,
};

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Create,
    Update,
    Get,
    List,
    Todo,
}

impl Operation {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Create => "TaskCreate",
            Self::Update => "TaskUpdate",
            Self::Get => "TaskGet",
            Self::List => "TaskList",
            Self::Todo => "TodoWrite",
        }
    }

    pub(super) fn run(
        self,
        board: &mut Map<String, Value>,
        input: &Value,
    ) -> Result<ToolOutput, String> {
        if !input.is_object() || input.get("INVALID_JSON").is_some() {
            return Err("expected a JSON object".into());
        }
        if matches!(self, Self::Todo) {
            return replace_todos(board, input);
        }

        let mut tasks = saved_tasks(board)?.to_vec();
        match self {
            Self::Create => {
                let task = reserve_task(board, input)?;
                save_new_task(board, tasks, task)
            }
            Self::Update => {
                let output = update(&mut tasks, input)?;
                if board.get("tasks").is_some() {
                    board.insert("tasks".into(), json!(tasks));
                }
                Ok(output)
            }
            Self::Get => get_task(&tasks, input),
            Self::List => Ok(list_tasks(&tasks)),
            Self::Todo => unreachable!(),
        }
    }
}

fn replace_todos(board: &mut Map<String, Value>, input: &Value) -> Result<ToolOutput, String> {
    let todos = input["todos"].as_array().ok_or("todos must be an array")?;
    for todo in todos {
        string(todo, "content")?;
        string(todo, "activeForm")?;
        if !STATUSES.contains(&string(todo, "status")?) {
            return Err("invalid todo status".into());
        }
    }
    let old = board
        .insert("todos".into(), json!(todos))
        .unwrap_or_else(|| json!([]));
    Ok(
        ToolOutput::ok("Checklist updated.")
            .with_response(json!({"oldTodos":old,"newTodos":todos})),
    )
}

fn get_task(tasks: &[Value], input: &Value) -> Result<ToolOutput, String> {
    let id = string(input, "taskId")?;
    let task = tasks.iter().find(|row| row["id"] == id).map(|row| {
        project(
            row,
            &[
                "id",
                "subject",
                "description",
                "status",
                "blocks",
                "blockedBy",
            ],
        )
    });
    let text = task
        .as_ref()
        .map_or_else(|| format!("Task #{id} was not found."), Value::to_string);
    Ok(ToolOutput::ok(text).with_response(json!({"task":task})))
}

fn list_tasks(tasks: &[Value]) -> ToolOutput {
    let rows: Vec<_> = tasks
        .iter()
        .map(|row| {
            let mut summary = project(row, &["id", "subject", "status", "owner"]);
            let blocked: Vec<_> = outstanding_blockers(row, tasks).collect();
            summary["blockedBy"] = json!(blocked);
            summary
        })
        .collect();
    let text = if rows.is_empty() {
        "No tasks found.".into()
    } else {
        json!(rows).to_string()
    };
    ToolOutput::ok(text).with_response(json!({"tasks":rows}))
}
