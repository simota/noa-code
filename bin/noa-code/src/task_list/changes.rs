use noa_code_core::ToolOutput;
use serde_json::{Map, Value, json};

use super::STATUSES;

pub(super) fn saved_tasks(board: &Map<String, Value>) -> Result<&[Value], String> {
    match board.get("tasks") {
        Some(Value::Array(tasks)) if tasks.iter().all(Value::is_object) => Ok(tasks),
        None => Ok(&[]),
        _ => Err("invalid saved task list".into()),
    }
}

pub(super) fn reserve_task(board: &mut Map<String, Value>, input: &Value) -> Result<Value, String> {
    let subject = string(input, "subject")?;
    let description = string(input, "description")?;
    let id = board
        .get("nextId")
        .map_or(Some(1), Value::as_u64)
        .ok_or("invalid next task ID")?;
    let next = id.checked_add(1).ok_or("task ID limit reached")?;
    let mut task = json!({"id":id.to_string(),"subject":subject,"description":description,
        "status":"pending","blocks":[],"blockedBy":[]});
    if input.get("activeForm").is_some() {
        task["activeForm"] = json!(string(input, "activeForm")?);
    }
    if let Some(metadata) = input.get("metadata") {
        task["metadata"] = json!(metadata.as_object().ok_or("metadata must be an object")?);
    }
    board.insert("nextId".into(), json!(next));
    Ok(task)
}

pub(super) fn save_new_task(
    board: &mut Map<String, Value>,
    mut rows: Vec<Value>,
    task: Value,
) -> Result<ToolOutput, String> {
    let id = task["id"].as_str().expect("allocated task ID");
    if rows.iter().any(|row| row["id"] == id) {
        return Err(format!("Task #{id} already exists."));
    }
    let subject = task["subject"].as_str().expect("validated task subject");
    let output = ToolOutput::ok(format!("Task #{id} created: {subject}"))
        .with_response(json!({"task":{"id":id,"subject":subject}}));
    let number = id.parse::<u64>().expect("numeric task ID");
    let index = rows
        .iter()
        .position(|row| {
            row["id"]
                .as_str()
                .and_then(|value| value.parse::<u64>().ok())
                .is_some_and(|id| id > number)
        })
        .unwrap_or(rows.len());
    rows.insert(index, task);
    board.insert("tasks".into(), json!(rows));
    Ok(output)
}

pub(super) fn missing_task(id: &str) -> ToolOutput {
    let error = format!("Task #{id} was not found.");
    ToolOutput::ok(&error).with_response(json!({
        "taskId":id,"success":false,"updatedFields":[],"error":error
    }))
}

pub(super) fn update(tasks: &mut Vec<Value>, input: &Value) -> Result<ToolOutput, String> {
    let id = string(input, "taskId")?;
    let Some(index) = tasks.iter().position(|task| task["id"] == id) else {
        return Ok(missing_task(id));
    };
    let claimant = teammate_claimant(&tasks[index], input, id)?;
    let mut changed = Vec::new();
    let mut status_change = None;
    if let Some(value) = input.get("status") {
        let status = value.as_str().ok_or("status must be a string")?;
        if !STATUSES.contains(&status) && status != "deleted" {
            return Err("invalid task status".into());
        }
        if tasks[index]["status"] != status {
            status_change = Some(json!({"from":tasks[index]["status"],"to":status}));
            changed.push("status");
        }
        if status == "deleted" {
            tasks.remove(index);
            for task in &mut *tasks {
                for key in ["blocks", "blockedBy"] {
                    if let Some(edges) = task[key].as_array_mut() {
                        edges.retain(|edge| edge != id);
                    }
                }
            }
            return Ok(update_result(id, changed, status_change));
        }
        tasks[index]["status"] = json!(status);
    }
    for key in ["subject", "description", "activeForm", "owner"] {
        if let Some(value) = input.get(key) {
            let value = value
                .as_str()
                .ok_or_else(|| format!("{key} must be a string"))?;
            if tasks[index][key] != value {
                tasks[index][key] = json!(value);
                changed.push(key);
            }
        }
    }
    if let Some(patch) = input.get("metadata")
        && patch_metadata(&mut tasks[index], patch)?
    {
        changed.push("metadata");
    }
    add_dependencies(tasks, index, id, input, &mut changed)?;
    if let Some(claimant) = claimant {
        if let Some(blocker) = outstanding_blockers(&tasks[index], tasks).next() {
            return Err(format!(
                "Cannot claim task #{id}: blocked by task #{blocker}."
            ));
        }
        if tasks[index]["owner"] != claimant {
            tasks[index]["owner"] = claimant.into();
            changed.push("owner");
        }
    }
    Ok(update_result(id, changed, status_change))
}

fn patch_metadata(task: &mut Value, patch: &Value) -> Result<bool, String> {
    let patch = patch.as_object().ok_or("metadata must be an object")?;
    let mut metadata = task["metadata"].as_object().cloned().unwrap_or_default();
    for (key, value) in patch {
        if value.is_null() {
            metadata.remove(key);
        } else {
            metadata.insert(key.clone(), value.clone());
        }
    }
    if task["metadata"].as_object() == Some(&metadata) {
        return Ok(false);
    }
    task["metadata"] = json!(metadata);
    Ok(true)
}

fn add_dependencies(
    tasks: &mut [Value],
    index: usize,
    id: &str,
    input: &Value,
    changed: &mut Vec<&str>,
) -> Result<(), String> {
    for (argument, edge, inverse) in [
        ("addBlocks", "blocks", "blockedBy"),
        ("addBlockedBy", "blockedBy", "blocks"),
    ] {
        if let Some(targets) = input.get(argument) {
            let targets = targets
                .as_array()
                .ok_or_else(|| format!("{argument} must be an array"))?;
            let mut new_edge = false;
            for target in targets {
                let target = target.as_str().ok_or("task dependencies must be IDs")?;
                let other = tasks
                    .iter()
                    .position(|task| task["id"] == target)
                    .filter(|&other| other != index)
                    .ok_or_else(|| format!("Invalid dependency #{target}."))?;
                new_edge |= add_edge(&mut tasks[index], edge, target);
                add_edge(&mut tasks[other], inverse, id);
            }
            if new_edge {
                changed.push(edge);
            }
        }
    }
    Ok(())
}

fn teammate_claimant(task: &Value, input: &Value, id: &str) -> Result<Option<String>, String> {
    let Some(teammate) = crate::background_tasks::current_teammate_name() else {
        return Ok(None);
    };
    let self_assignment = input["owner"] == teammate;
    let starting = input.get("owner").is_none() && input["status"] == "in_progress";
    if input["status"] == "deleted" || !(self_assignment || starting) {
        return Ok(None);
    }
    if let Some(owner) = task["owner"].as_str().filter(|owner| !owner.is_empty()) {
        return if owner == teammate {
            Ok(None)
        } else {
            Err(format!(
                "Cannot claim task #{id}: already assigned to {owner}."
            ))
        };
    }
    if !matches!(task["status"].as_str(), Some("pending" | "in_progress")) {
        return Err(format!(
            "Cannot claim task #{id}: the task is no longer available."
        ));
    }
    Ok(Some(teammate))
}

pub(super) fn outstanding_blockers<'a>(
    task: &'a Value,
    tasks: &'a [Value],
) -> impl Iterator<Item = &'a str> {
    dependencies(task, "blockedBy").filter(|id| {
        tasks
            .iter()
            .any(|task| task["id"] == *id && task["status"] != "completed")
    })
}

fn add_edge(task: &mut Value, key: &str, id: &str) -> bool {
    let mut edges = dependencies(task, key)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if edges.iter().any(|edge| edge == id) {
        return false;
    }
    edges.push(id.to_owned());
    task[key] = json!(edges);
    true
}

fn dependencies<'a>(task: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    task[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn update_result(id: &str, fields: Vec<&str>, status_change: Option<Value>) -> ToolOutput {
    let mut response = json!({"taskId":id,"success":true,"updatedFields":fields});
    if let Some(change) = status_change {
        response["statusChange"] = change;
    }
    ToolOutput::ok(format!("Updated task #{id}.")).with_response(response)
}

pub(super) fn project(record: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|&field| Some((field.to_owned(), record.get(field)?.clone())))
            .collect(),
    )
}

pub(super) fn string<'a>(record: &'a Value, key: &str) -> Result<&'a str, String> {
    record[key]
        .as_str()
        .ok_or_else(|| format!("{key} must be a string"))
}
